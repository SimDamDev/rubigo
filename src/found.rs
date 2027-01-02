//! Apps of the catalog that are on this computer although Rubigo did not install them.
//!
//! Windows keeps one entry per program under the `Uninstall` keys of the registry: the list shown
//! in Settings > Apps > Installed apps. An entry is matched to an app by name. Elsewhere nothing
//! is looked up.

use std::collections::BTreeMap;

use crate::catalog::{App, DownloadFormat, Installer, InstallerKind};
use crate::install::{self, Db, Installed};
#[cfg(any(windows, test))]
use crate::setup::Proof;

/// One program that Windows lists as installed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Program {
    pub name: String,
    pub version: Option<String>,
    pub publisher: String,
    /// Its executable, when the entry names one. Else its shortcut in the Start menu.
    pub exe: Option<String>,
    /// Installed for all the users of this computer, not only for this one.
    pub everyone: bool,
    /// When Windows last wrote this entry, in its own units.
    pub written: u64,
}

impl Program {
    /// The command that opens it. The Explorer opens shortcuts: they are not programs.
    fn run(&self) -> Vec<String> {
        match &self.exe {
            Some(link) if link.to_lowercase().ends_with(".lnk") => {
                vec!["explorer.exe".into(), link.clone()]
            }
            exe => exe.iter().cloned().collect(),
        }
    }
}

/// The records of `db`, plus one for each app that is installed without Rubigo.
pub fn merge(db: &Db, apps: &[App]) -> Db {
    let mut all = merge_programs(db, apps, &programs());
    install::add_offers(&mut all);
    all
}

fn merge_programs(db: &Db, apps: &[App], programs: &[Program]) -> Db {
    let mut all: BTreeMap<String, Installed> = db.apps.clone();
    for app in apps {
        let Some(program) = find(app, programs) else {
            continue;
        };
        match all.get_mut(&app.id) {
            // Winget and the setup programs do not tell Rubigo all of this.
            Some(rec) => {
                if rec.version.is_none() {
                    rec.version = program.version.clone();
                }
                if let Some(listed) = &program.version
                    && let Some(version) = install::finished_since(app, rec, listed)
                {
                    rec.version = Some(version);
                }
                if rec.run.is_empty() {
                    rec.run = program.run();
                }
            }
            None => {
                if let Some(rec) = record(app, program) {
                    all.insert(app.id.clone(), rec);
                }
            }
        }
    }
    Db { apps: all }
}

/// Does Windows still list this app?
pub fn listed(name: &str, developer: &str) -> bool {
    programs().iter().any(|p| same(name, developer, p))
}

/// What Windows knows of an app, to compare before and after its setup program.
#[cfg(any(windows, test))]
pub struct Trace {
    /// Its entries, each with the size and the date of its program.
    own: Vec<(Program, Option<(u64, std::time::SystemTime)>)>,
    /// The names of all the entries.
    names: Vec<String>,
}

#[cfg(windows)]
pub fn trace(app: &App) -> Trace {
    trace_in(app, programs())
}

#[cfg(any(windows, test))]
fn trace_in(app: &App, programs: Vec<Program>) -> Trace {
    let names = programs.iter().map(|p| p.name.clone()).collect();
    let own = programs
        .into_iter()
        .filter(|p| same(&app.name, &app.developer, p))
        .map(|p| {
            let file = p.exe.as_ref().and_then(|exe| std::fs::metadata(exe).ok());
            let stamp = file.and_then(|f| Some((f.len(), f.modified().ok()?)));
            (p, stamp)
        })
        .collect();
    Trace { own, names }
}

#[cfg(any(windows, test))]
impl Trace {
    /// What changed since `before`.
    pub fn since(&self, before: &Self) -> Proof {
        let entry = |p: &Program| (p.name.clone(), p.version.clone(), p.everyone, p.written);
        if self.own.is_empty() {
            // Windows may list the app under a name that Rubigo does not match: then any new entry
            // counts. But an entry that was there and is gone is an update halfway.
            let new = self.names.iter().any(|n| !before.names.contains(n));
            return match before.own.is_empty() && new {
                true => Proof::Listed,
                false => Proof::Nothing,
            };
        }
        let old: Vec<_> = before.own.iter().map(|(p, _)| entry(p)).collect();
        if self.own.iter().any(|(p, _)| !old.contains(&entry(p))) {
            return Proof::Listed;
        }
        let other = |file: &Option<(u64, std::time::SystemTime)>| {
            file.is_some() && !before.own.iter().any(|(_, old)| old == file)
        };
        match self.own.iter().any(|(_, file)| other(file)) {
            true => Proof::Files,
            false => Proof::Nothing,
        }
    }
}

/// Is the copy in place installed for all the users? False when this user also has their own.
pub fn for_everyone(name: &str, developer: &str) -> bool {
    all_for_everyone(name, developer, &programs())
}

fn all_for_everyone(name: &str, developer: &str, programs: &[Program]) -> bool {
    let mut copies = programs
        .iter()
        .filter(|p| same(name, developer, p))
        .peekable();
    copies.peek().is_some() && copies.all(|p| p.everyone)
}

/// The entry of `app`. Of several (an old version left behind), the latest.
fn find<'a>(app: &App, programs: &'a [Program]) -> Option<&'a Program> {
    let mut best: Option<&Program> = None;
    for p in programs
        .iter()
        .filter(|p| same(&app.name, &app.developer, p))
    {
        let later = |b: &Program| match (&p.version, &b.version) {
            (Some(new), Some(old)) => install::newer(new, old),
            (new, old) => new.is_some() && old.is_none(),
        };
        if best.is_none_or(later) {
            best = Some(p);
        }
    }
    best
}

/// "Audacity 3.7.9" is Audacity, "Bitwarden CLI" is not Bitwarden.
fn same(name: &str, developer: &str, program: &Program) -> bool {
    let want = plain(name);
    let mut got = words(&program.name);
    if got.concat() == want {
        return !want.is_empty();
    }
    // "Mozilla Thunderbird": the name of the publisher comes first.
    let by_developer = !developer.is_empty() && plain(&program.publisher) == plain(developer);
    if by_developer && got.first().is_some_and(|w| *w == plain(developer)) {
        got.remove(0);
        return !want.is_empty() && got.concat() == want;
    }
    false
}

fn plain(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of a program name, without its version, its architecture or what is in brackets.
fn words(name: &str) -> Vec<String> {
    const NOISE: [&str; 10] = [
        "x64", "x86", "arm64", "64bit", "32bit", "version", "esr", "media", "player", "user",
    ];
    let mut depth = 0;
    let open: String = name
        .chars()
        .filter(|c| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => return depth <= 0,
            }
            false
        })
        .collect();
    open.split_whitespace()
        // "3.7.9" and "3.0.6-1" are versions, "7-Zip" is a name.
        .filter(|w| {
            !w.trim_start_matches('v')
                .chars()
                .all(|c| c.is_ascii_digit() || ".-_+".contains(c))
        })
        .map(plain)
        .filter(|w| !w.is_empty() && !NOISE.contains(&w.as_str()))
        .collect()
}

/// A record like the one Rubigo writes when it installs the app itself. winget knows the programs
/// it did not install, so its installer is taken first: it can remove them. For the others the
/// record says "setup program", so an update never unpacks a second copy next to the first.
fn record(app: &App, program: &Program) -> Option<Installed> {
    let usable = install::candidates(app);
    let is = |i: &&&Installer, setup: bool| match &i.kind {
        InstallerKind::Winget { .. } => !setup,
        InstallerKind::Download(d) => setup && d.format == DownloadFormat::Installer,
        _ => false,
    };
    let mut installer: Installer = usable
        .iter()
        .find(|i| is(i, false))
        .or_else(|| usable.iter().find(|i| is(i, true)))
        .or_else(|| usable.first())
        .map(|i| (*i).clone())?;
    if let InstallerKind::Download(d) = &mut installer.kind {
        d.format = DownloadFormat::Installer;
    }
    Some(Installed {
        method: "found on this computer".into(),
        installer,
        version: program.version.clone(),
        run: program.run(),
        dir: None,
        files: Vec::new(),
        offered: None,
    })
}

/// `"C:\Program Files\X\x.exe",0` -> `C:\Program Files\X\x.exe`. Only an executable that looks
/// like the app itself: many entries name an icon file or their uninstaller.
#[cfg(any(windows, test))]
fn exe_of(icon: &str) -> Option<String> {
    let path = match icon.rsplit_once(',') {
        Some((path, n)) if n.trim().trim_start_matches('-').parse::<u32>().is_ok() => path,
        _ => icon,
    };
    let path = path.trim().trim_matches('"');
    let file = path.rsplit(['\\', '/']).next()?.to_lowercase();
    let helper = ["unins", "setup", "install", "msiexec"]
        .iter()
        .any(|w| file.contains(w));
    // A drive letter: never a file on a network share.
    let local = path.as_bytes().get(1..3) == Some(br":\");
    (file.ends_with(".exe") && !helper && local).then(|| path.to_owned())
}

#[cfg(not(windows))]
fn programs() -> Vec<Program> {
    Vec::new()
}

#[cfg(windows)]
fn programs() -> Vec<Program> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    const PATHS: [&str; 2] = [
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];
    let links = shortcuts();
    let mut out = Vec::new();
    for (root, everyone) in [(CURRENT_USER, false), (LOCAL_MACHINE, true)] {
        for path in PATHS {
            let Ok(list) = root.open(path) else { continue };
            read_list(&list, everyone, &links, &mut out);
        }
    }
    out
}

/// The programs of one `Uninstall` key.
#[cfg(windows)]
fn read_list(
    list: &windows_registry::Key,
    everyone: bool,
    links: &[(String, String)],
    out: &mut Vec<Program>,
) {
    let Ok(keys) = list.keys() else { return };
    for key in keys.filter_map(|k| list.open(k).ok()) {
        let text = |v: &str| key.get_string(v).ok().filter(|s| !s.trim().is_empty());
        let Some(name) = text("DisplayName") else {
            continue;
        };
        let link = link_of(&name, links);
        out.push(Program {
            name,
            version: text("DisplayVersion"),
            publisher: text("Publisher").unwrap_or_default(),
            exe: text("DisplayIcon")
                .and_then(|i| exe_of(&i))
                .filter(|p| std::path::Path::new(p).is_file())
                .or(link),
            everyone,
            written: written(&key),
        });
    }
}

/// When a registry key was last written, as Windows counts the time. 0 when it does not say.
#[cfg(windows)]
fn written(key: &windows_registry::Key) -> u64 {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Registry::RegQueryInfoKeyW;
    let mut time = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: the key is open, and Windows accepts null for what is not asked.
    unsafe {
        RegQueryInfoKeyW(
            key.as_raw(),
            null_mut(),
            null_mut(),
            null(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut time,
        );
    }
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// The shortcut of a program, from the name that Windows lists.
#[cfg(any(windows, test))]
fn link_of(name: &str, links: &[(String, String)]) -> Option<String> {
    let name = words(name).concat();
    let (_, path) = links.iter().find(|(link, _)| *link == name)?;
    Some(path.clone())
}

/// The shortcuts of the Start menu: the plain name and the file of each.
#[cfg(windows)]
fn shortcuts() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for root in ["APPDATA", "ProgramData"] {
        if let Some(root) = std::env::var_os(root) {
            let menu = std::path::Path::new(&root).join(r"Microsoft\Windows\Start Menu\Programs");
            shortcuts_in(&menu, 2, &mut out);
        }
    }
    out
}

/// The shortcuts in `dir` and in the folders under it, `depth` levels down.
#[cfg(any(windows, test))]
fn shortcuts_in(dir: &std::path::Path, depth: u8, out: &mut Vec<(String, String)>) {
    for path in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
    {
        if path.is_dir() {
            if depth > 0 {
                shortcuts_in(&path, depth - 1, out);
            }
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let (Some(name), Some(file)) = (path.file_stem(), path.to_str())
        {
            out.push((plain(&name.to_string_lossy()), file.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(name: &str, publisher: &str, version: &str) -> Program {
        Program {
            name: name.into(),
            version: Some(version.into()),
            publisher: publisher.into(),
            exe: None,
            everyone: false,
            written: 0,
        }
    }

    fn app(name: &str) -> App {
        serde_json::from_value(serde_json::json!({
            "id": "org.example.App", "name": name, "summary": "", "license": "MIT",
            "homepage": "", "source_code": "", "topics": [], "installers": []
        }))
        .unwrap()
    }

    #[test]
    fn an_installation_leaves_a_trace_in_windows() {
        let app = app("App");
        let other = program("Other", "", "1.0");
        let old = program("App 1.0", "", "1.0");
        let touched = Program {
            written: 7,
            ..old.clone()
        };
        let since = |before: &[&Program], now: &[&Program]| {
            let trace = |list: &[&Program]| trace_in(&app, list.iter().copied().cloned().collect());
            trace(now).since(&trace(before))
        };
        let new = program("App 2.0", "", "2.0");
        for (before, now, proof) in [
            (&[&other, &old][..], &[&other, &old][..], Proof::Nothing),
            (&[&other, &old], &[&other, &new], Proof::Listed),
            // The same version, written again.
            (&[&old], &[&touched], Proof::Listed),
            // Another app was installed meanwhile.
            (&[&old], &[&old, &other], Proof::Nothing),
            // The old one is removed, the new one not there yet.
            (&[&old, &other], &[&other], Proof::Nothing),
            (&[&old], &[&other], Proof::Nothing),
            (&[&other], &[&other, &new], Proof::Listed),
            // Listed under a name that is not the one of the catalog.
            (&[], &[&other], Proof::Listed),
            (&[&other], &[&other], Proof::Nothing),
        ] {
            assert_eq!(since(before, now), proof, "{before:?} {now:?}");
        }
    }

    #[test]
    fn another_program_file_is_a_weaker_trace() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("app.exe");
        let app = app("App");
        let listed = Program {
            exe: Some(exe.display().to_string()),
            ..program("App", "", "1.0")
        };
        let trace = || trace_in(&app, vec![listed.clone()]);
        std::fs::write(&exe, "1").unwrap();
        let before = trace();
        assert_eq!(trace().since(&before), Proof::Nothing);
        // Removed, before the new one comes.
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(trace().since(&before), Proof::Nothing);
        std::fs::write(&exe, "22").unwrap();
        assert_eq!(trace().since(&before), Proof::Files);
    }

    /// In a key of its own, not in the list of this computer.
    #[cfg(windows)]
    #[test]
    fn windows_says_when_an_entry_was_written() {
        let path = format!(r"Software\Rubigo test {}", std::process::id());
        let list = windows_registry::CURRENT_USER.create(&path).unwrap();
        let key = list.create("App").unwrap();
        let read = || {
            let mut out = Vec::new();
            read_list(&list, false, &[], &mut out);
            trace_in(&app("App"), out)
        };
        key.set_string("DisplayName", "App").unwrap();
        key.set_string("DisplayVersion", "1.0").unwrap();
        let before = read();
        let same = read().since(&before);
        std::thread::sleep(std::time::Duration::from_millis(50));
        key.set_string("EstimatedSize", "1").unwrap();
        let touched = read().since(&before);
        windows_registry::CURRENT_USER.remove_tree(&path).unwrap();
        // A date of Windows, in tenths of a microsecond since 1601: this one is 2024.
        let date = 133_485_408_000_000_000;
        assert!(before.own.len() == 1 && before.own[0].0.written > date);
        assert_eq!((same, touched), (Proof::Nothing, Proof::Listed));
    }

    #[test]
    fn a_shortcut_is_opened_by_the_explorer() {
        let open = |exe: Option<&str>| {
            let exe = exe.map(str::to_owned);
            Program {
                exe,
                ..Program::default()
            }
            .run()
        };
        assert_eq!(open(Some(r"C:\a\b.exe")), [r"C:\a\b.exe"]);
        assert_eq!(open(Some(r"C:\a\B.lnk")), ["explorer.exe", r"C:\a\B.lnk"]);
        assert!(open(None).is_empty());
    }

    #[test]
    fn shortcuts_are_found_two_folders_down_and_no_deeper() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("1").join("2").join("3");
        std::fs::create_dir_all(&deep).unwrap();
        for (dir, name) in deep.ancestors().zip(["Three", "Two 2.0", "One", "Zero"]) {
            std::fs::write(dir.join(format!("{name}.lnk")), "").unwrap();
            std::fs::write(dir.join(format!("{name}.url")), "").unwrap();
        }
        let mut found = Vec::new();
        shortcuts_in(dir.path(), 2, &mut found);
        found.sort();
        let names: Vec<_> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["one", "two20", "zero"]);
        assert!(found[0].1.ends_with("One.lnk"));
        assert_eq!(link_of("One 1.5 (x64)", &found), Some(found[0].1.clone()));
        assert_eq!(link_of("Other", &found), None);
    }

    /// Only reads the lists of this computer. A Windows without any program or shortcut does not
    /// exist.
    #[cfg(windows)]
    #[test]
    fn windows_gives_its_programs_and_its_shortcuts() {
        let links = shortcuts();
        assert!(!links.is_empty());
        assert!(
            links
                .iter()
                .all(|(_, f)| f.to_lowercase().ends_with(".lnk"))
        );
        let list = programs();
        assert!(list.iter().all(|p| !p.name.is_empty()));
        let mut shared = list.iter().map(|p| words(&p.name).concat());
        let shared = shared.find(|n| all_for_everyone(n, "", &list));
        assert!(for_everyone(&shared.unwrap(), ""));
        assert!(!for_everyone("no program has this name", ""));
    }

    #[test]
    fn a_copy_for_everyone_is_told_from_a_personal_one() {
        let mine = program("LightCraft", "", "0.21.1");
        let shared = Program {
            everyone: true,
            ..mine.clone()
        };
        let ask = |list: &[Program]| all_for_everyone("LightCraft", "", list);
        assert!(ask(std::slice::from_ref(&shared)));
        assert!(!ask(std::slice::from_ref(&mine)));
        assert!(!ask(&[shared, mine]));
        assert!(!ask(&[]));
    }

    #[test]
    fn same_reads_the_names_that_windows_shows() {
        for (app, developer, name, publisher) in [
            ("7-Zip", "Igor Pavlov", "7-Zip 26.05 (x64)", "Igor Pavlov"),
            (
                "7-Zip",
                "Igor Pavlov",
                "7-Zip 24.09 (x64 edition)",
                "Igor Pavlov",
            ),
            (
                "Audacity",
                "Audacity team",
                "Audacity 3.7.9",
                "Audacity Team",
            ),
            ("GIMP", "The GIMP Team", "GIMP 3.0.6-1", "The GIMP Team"),
            ("HandBrake", "The HandBrake Team", "HandBrake 1.11.2", ""),
            (
                "MKVToolNix",
                "Moritz Bunkus",
                "MKVToolNix (64-bit)",
                "Moritz Bunkus",
            ),
            (
                "Thunderbird",
                "Mozilla",
                "Mozilla Thunderbird ESR (x64 fr)",
                "Mozilla",
            ),
            ("VLC", "VideoLAN", "VLC media player", "VideoLAN"),
            ("VSCodium", "", "VSCodium (User)", "VSCodium"),
            ("Agent HUD", "jazzenchen", "Agent HUD", "agenthud"),
        ] {
            assert!(
                same(app, developer, &program(name, publisher, "1")),
                "{name}"
            );
        }
    }

    #[test]
    fn same_keeps_other_programs_apart() {
        for (app, developer, name, publisher) in [
            (
                "Bitwarden",
                "Bitwarden Inc.",
                "Bitwarden CLI",
                "Bitwarden Inc.",
            ),
            (
                "ArtCraft",
                "ArtCraft",
                "ArtCraft Launcher",
                "Learning Machines LLC",
            ),
            ("Chord", "", "Chord Studio", ""),
            ("Thunderbird", "Mozilla", "Acme Thunderbird", "Acme"),
            ("Thunderbird", "Mozilla", "", "Mozilla"),
            ("Thunderbird", "Mozilla", "Mozilla 1.0", "Mozilla"),
        ] {
            assert!(
                !same(app, developer, &program(name, publisher, "1")),
                "{name}"
            );
        }
    }

    #[test]
    fn exe_of_takes_the_program_only() {
        let ok = Some(r"C:\Program Files\X\x.exe".to_owned());
        assert_eq!(exe_of(r"C:\Program Files\X\x.exe"), ok);
        assert_eq!(exe_of(r"C:\Program Files\X\x.exe,0"), ok);
        assert_eq!(exe_of(r#""C:\Program Files\X\x.exe",-101"#), ok);
        for icon in [
            "",
            r"C:\X\x.ico",
            r"C:\X\unins000.exe",
            r"C:\X\Setup.exe,0",
            r"C:\Windows\System32\msiexec.exe",
            r"\\server\share\x.exe",
            "x.exe",
        ] {
            assert_eq!(exe_of(icon), None, "{icon}");
        }
    }

    /// The user finished the setup after Rubigo stopped looking. Rainmeter is "5.0.2.5423" in the
    /// catalog and "5.0.2" in Windows.
    #[test]
    fn an_update_that_ends_later_is_seen() {
        let app: App = serde_json::from_value(serde_json::json!({
            "id": "org.example.App", "name": "App", "summary": "", "license": "MIT",
            "homepage": "", "source_code": "", "topics": [], "installers": [{
                "platform": crate::catalog::Platform::current(), "kind": "download",
                "format": "installer", "url": "https://example.org/a.exe", "version": "5.0.2.5423"
            }]
        }))
        .unwrap();
        let after = |recorded: &str, listed: &str| {
            let mut db = merge_programs(
                &Db::default(),
                std::slice::from_ref(&app),
                &[program("App", "", recorded)],
            );
            let on_pc = [program("App", "", listed)];
            db = merge_programs(&db, std::slice::from_ref(&app), &on_pc);
            db.apps["org.example.App"].version.clone().unwrap()
        };
        assert_eq!(after("5.0.1.4000", "5.0.2"), "5.0.2.5423");
        assert_eq!(after("5.0.1.4000", "5.0.2.5423"), "5.0.2.5423");
        // Another build of the same version was there before: nothing says which one is there now.
        assert_eq!(after("5.0.2.5000", "5.0.2"), "5.0.2.5000");
        // A number of another kind proves nothing.
        for listed in ["5.0.1", "5", "5.0", "2026.12", "5.0.3"] {
            assert_eq!(after("5.0.1.4000", listed), "5.0.1.4000", "{listed}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn merge_adds_the_latest_copy_and_keeps_the_records() {
        let app: App = serde_json::from_str(
            r#"{"id":"org.example.App","name":"App","summary":"","license":"MIT",
                "homepage":"","source_code":"","topics":[],"installers":[{"platform":"windows",
                "kind":"download","format":"archive","url":"https://example.org/a.zip",
                "version":"3.0"}]}"#,
        )
        .unwrap();
        let on_pc = [program("App 1.0", "", "1.0"), program("App 2.0", "", "2.0")];
        let apps = [app];
        let all = merge_programs(&Db::default(), &apps, &on_pc);
        let rec = &all.apps["org.example.App"];
        assert_eq!(rec.version.as_deref(), Some("2.0"));
        // The catalog offers an archive: it would land next to the installed copy.
        assert!(install::update_for(&apps[0], rec).is_none());

        let mut db = Db::default();
        let mut own = rec.clone();
        own.version = Some("0.5".into());
        db.apps.insert("org.example.App".into(), own);
        let all = merge_programs(&db, &apps, &on_pc);
        assert_eq!(all.apps["org.example.App"].version.as_deref(), Some("0.5"));
    }
}
