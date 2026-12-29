//! Tell people whether to update, also when Rubigo is closed.
//!
//! `rubigo notify` reads the signed catalog, compares it with the installed apps, shows one Windows
//! notification for what is new, and ends. The task scheduler of Windows runs it, only when the user
//! asked for it. Nothing is updated here: a click opens the Updates page.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::catalog::{App, InstallerKind};
use crate::install::{self, Db, Installed};
use crate::{found, paths};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The new version ends a published security flaw.
    Fix,
    /// The new version passed the checks of the catalog.
    Update,
    /// A newer version exists; the catalog waits before it offers it.
    Wait,
    /// A newer version exists and did not pass the checks.
    Blocked,
    /// winget has a newer version. The catalog did not check it. Shown in the window only: the
    /// notification never asks winget.
    Winget,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Advice {
    pub kind: Kind,
    pub name: String,
    pub version: String,
}

impl Advice {
    /// The version without "v" or "desktop-v" in front.
    fn number(&self) -> &str {
        self.version
            .find(|c: char| c.is_ascii_digit())
            .map_or(&self.version, |i| &self.version[i..])
    }

    /// The advice alone, as a sentence.
    pub fn what_to_do(&self) -> &'static str {
        match self.kind {
            Kind::Fix => "Update now, it fixes a security flaw",
            Kind::Update => "You can update",
            Kind::Wait => "Wait, the new version is too recent to be checked",
            Kind::Blocked => "Do not update, the new version did not pass the checks",
            Kind::Winget => "Newer version, checked by winget, not by Rubigo",
        }
    }

    /// One line for a list of apps.
    pub fn line(&self) -> String {
        let what = match self.kind {
            Kind::Fix => "update now, it fixes a security flaw",
            Kind::Update => "you can update",
            Kind::Wait => "wait, it is too recent to be checked",
            Kind::Blocked => "do not update, it did not pass the checks",
            Kind::Winget => "newer version, checked by winget, not by Rubigo",
        };
        format!("{} {}: {what}", self.name, self.number())
    }
}

/// A version as people read it: "desktop-v2.1" is 2.1, and the build number that some setup programs
/// add at the end ("4.0.2.263060742") goes.
pub fn short(version: &str) -> &str {
    let v = version
        .find(|c: char| c.is_ascii_digit())
        .map_or(version, |i| &version[i..]);
    match v.rsplit_once('.') {
        Some((rest, build)) if rest.contains('.') && build.len() > 6 => rest,
        _ => v,
    }
}

/// What to do about a newer version of this installed app. None when there is nothing to say.
pub fn advise(app: &App, rec: &Installed) -> Option<Advice> {
    let advice = |kind, version: &str| Advice {
        kind,
        name: app.name.clone(),
        version: version.to_owned(),
    };
    let have = rec.version.as_deref()?;
    if let Some(inst) = install::update_for(app, rec) {
        let new = install::new_version(inst, rec);
        if matches!(inst.kind, InstallerKind::Winget { .. }) {
            return Some(advice(Kind::Winget, new));
        }
        // The flaw was in the pin before `fix.version`: a copy at that version or later is safe.
        let fixes = app
            .fix
            .as_ref()
            .is_some_and(|f| install::newer(&f.version, have) && !install::newer(&f.version, new));
        return Some(advice(if fixes { Kind::Fix } else { Kind::Update }, new));
    }
    let next = app
        .pending
        .as_ref()
        .filter(|p| install::newer(&p.version, have))?;
    let kind = match next.state.as_str() {
        "waiting" => Kind::Wait,
        "blocked" => Kind::Blocked,
        _ => return None, // a state this version of Rubigo does not know
    };
    Some(advice(kind, &next.version))
}

/// The advices for the installed apps, most pressing first, by app id.
pub fn advices<'a>(apps: impl IntoIterator<Item = &'a App>, db: &Db) -> Vec<(&'a str, Advice)> {
    let mut all: Vec<_> = apps
        .into_iter()
        .filter_map(|a| Some((a.id.as_str(), advise(a, db.apps.get(&a.id)?)?)))
        .collect();
    all.sort_by(|a, b| (a.1.kind, &a.1.name).cmp(&(b.1.kind, &b.1.name)));
    all
}

/// Title and text of the notification.
fn message(news: &[&Advice]) -> Option<(String, String)> {
    let first = news.first()?;
    if news.len() == 1 {
        let (name, v) = (&first.name, first.number());
        return Some(match first.kind {
            Kind::Fix => (
                format!("Update {name} now"),
                format!("Version {v} fixes a known security flaw."),
            ),
            Kind::Update => (
                format!("You can update {name}"),
                format!("Version {v} passed the checks of the catalog."),
            ),
            Kind::Wait => (
                format!("Wait before you update {name}"),
                format!("Version {v} is very recent. Rubigo will tell you once it is checked."),
            ),
            Kind::Blocked => (
                format!("Do not update {name} yet"),
                format!("Version {v} did not pass the checks. Keep the one you have."),
            ),
            Kind::Winget => (
                format!("winget has a newer {name}"),
                format!("Version {v} was checked by winget, not by Rubigo."),
            ),
        });
    }
    let ready = news
        .iter()
        .filter(|a| matches!(a.kind, Kind::Fix | Kind::Update))
        .count();
    let title = match (first.kind, ready) {
        (Kind::Fix, _) => "Update now: a security flaw is fixed".to_owned(),
        (_, 0) => "Wait before you update these apps".to_owned(),
        (_, 1) => "1 app can be updated".to_owned(),
        (_, n) => format!("{n} apps can be updated"),
    };
    let mut lines: Vec<String> = news.iter().take(3).map(|a| a.line()).collect();
    if news.len() > 3 {
        lines.push(format!("and {} more", news.len() - 3));
    }
    Some((title, lines.join("\n")))
}

/// What was already said, by app id: each advice is given once.
type Told = BTreeMap<String, String>;

/// The advices not given yet, and what to remember once they are.
fn unsaid<'a>(all: &'a [(&str, Advice)], told: &Told) -> (Vec<&'a Advice>, Told) {
    let now: Told = all
        .iter()
        .map(|(id, a)| ((*id).to_owned(), format!("{:?} {}", a.kind, a.version)))
        .collect();
    let news = all
        .iter()
        .filter(|(id, _)| told.get(*id) != now.get(*id))
        .map(|(_, a)| a)
        .collect();
    (news, now)
}

/// The command `rubigo notify`.
pub fn run(source: &str) -> Result<()> {
    let (catalog, _) = crate::catalog::load(source)?;
    let db = found::merge(&Db::load(), &catalog.apps);
    let all = advices(&catalog.apps, &db);
    let file = paths::data_dir().join("notified.json");
    let told: Told = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let (news, now) = unsaid(&all, &told);
    for a in &news {
        println!("{}", a.line());
    }
    if let Some((title, text)) = message(&news) {
        show(&title, &text)?;
    }
    if now != told {
        std::fs::create_dir_all(paths::data_dir())?;
        std::fs::write(&file, serde_json::to_string_pretty(&now)?)?;
    }
    Ok(())
}

#[cfg(windows)]
pub use windows_only::{enabled, set_enabled, show};

#[cfg(not(windows))]
fn show(_title: &str, _text: &str) -> Result<()> {
    anyhow::bail!("notifications exist on Windows only")
}

#[cfg(windows)]
mod windows_only {
    use std::path::Path;
    use std::process::Command;

    use anyhow::{Context, Result, bail};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;
    use windows_registry::CURRENT_USER;

    use crate::{install, paths};

    /// The name Windows knows Rubigo by, and the task that runs `rubigo notify`.
    const APP: &str = "ch.simdam.rubigo";
    const TASK: &str = "Rubigo update notices";

    pub(super) fn xml(text: &str) -> String {
        text.chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .map(|c| match c {
                '&' => "&amp;".into(),
                '<' => "&lt;".into(),
                '>' => "&gt;".into(),
                '"' => "&quot;".into(),
                '\'' => "&apos;".into(),
                c => c.to_string(),
            })
            .collect()
    }

    /// Windows shows a notification only for an app it knows: name, icon, and what a click opens.
    fn register() -> Result<()> {
        let icon = paths::data_dir().join("rubigo.png");
        std::fs::create_dir_all(paths::data_dir())?;
        std::fs::write(&icon, include_bytes!("../assets/icon-128.png"))?;
        let key = CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{APP}"))?;
        key.set_string("DisplayName", "Rubigo")?;
        key.set_string("IconUri", icon.display().to_string())?;
        // The address `rubigo:` opens the Updates page. The command takes nothing from the address:
        // a web page that uses it can only open that page.
        let key = CURRENT_USER.create(r"Software\Classes\rubigo")?;
        key.set_string("", "URL:Rubigo")?;
        key.set_string("URL Protocol", "")?;
        let exe = std::env::current_exe()?;
        CURRENT_USER
            .create(r"Software\Classes\rubigo\shell\open\command")?
            .set_string("", format!("\"{}\" updates", exe.display()))?;
        Ok(())
    }

    pub fn show(title: &str, text: &str) -> Result<()> {
        register().context("telling Windows about Rubigo")?;
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(format!(
            "<toast activationType=\"protocol\" launch=\"rubigo:updates\"><visual>\
             <binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding>\
             </visual></toast>",
            xml(title),
            xml(text)
        )))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP))?
            .Show(&ToastNotification::CreateToastNotification(&doc)?)?;
        // Leaving at once can lose the notification.
        std::thread::sleep(std::time::Duration::from_millis(500));
        Ok(())
    }

    /// Every 6 hours, and as soon as possible after a missed time.
    pub(super) fn task_xml(exe: &Path) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Tells you when an app of Rubigo should be updated. Installs nothing.</Description></RegistrationInfo>
  <Triggers><CalendarTrigger>
    <Repetition><Interval>PT6H</Interval><Duration>P1D</Duration></Repetition>
    <StartBoundary>2026-01-01T09:00:00</StartBoundary>
    <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>
  </CalendarTrigger></Triggers>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT10M</ExecutionTimeLimit>
  </Settings>
  <Actions><Exec><Command>{}</Command><Arguments>notify</Arguments></Exec></Actions>
</Task>
"#,
            xml(&exe.display().to_string())
        )
    }

    fn schtasks(args: &[&str]) -> Result<std::process::Output> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut cmd = Command::new(Path::new(&root).join(r"System32\schtasks.exe"));
        cmd.args(args);
        install::hide_console(&mut cmd);
        cmd.output().context("starting schtasks")
    }

    pub fn enabled() -> bool {
        schtasks(&["/Query", "/TN", TASK]).is_ok_and(|o| o.status.success())
    }

    pub fn set_enabled(on: bool) -> Result<()> {
        let out = if on {
            let file = paths::data_dir().join("notify-task.xml");
            std::fs::create_dir_all(paths::data_dir())?;
            // schtasks reads UTF-16 with its mark.
            let text = task_xml(&std::env::current_exe()?);
            let bytes: Vec<u8> = std::iter::once(0xFEFF)
                .chain(text.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();
            std::fs::write(&file, bytes)?;
            let path = file.display().to_string();
            let out = schtasks(&["/Create", "/TN", TASK, "/XML", &path, "/F"]);
            let _ = std::fs::remove_file(&file);
            out?
        } else {
            schtasks(&["/Delete", "/TN", TASK, "/F"])?
        };
        if !out.status.success() {
            bail!(
                "Windows refused: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(pinned: &str, extra: &str) -> App {
        let os = std::env::consts::OS;
        serde_json::from_str(&format!(
            r#"{{"id":"org.x.App","name":"App","summary":"s","license":"MIT","homepage":"h","source_code":"s","topics":[],
                "installers":[{{"platform":"{os}","kind":"download","format":"binary","url":"https://x.org/f",
                "sha256":"{}","version":"{pinned}"}}]{extra}}}"#,
            "a".repeat(64)
        ))
        .unwrap()
    }

    fn have(app: &App, version: &str) -> Installed {
        Installed {
            method: "download".into(),
            installer: app.installers[0].clone(),
            version: Some(version.into()),
            run: vec![],
            dir: None,
            files: vec![],
            offered: None,
        }
    }

    fn kind(pinned: &str, extra: &str, version: &str) -> Option<Kind> {
        let app = app(pinned, extra);
        advise(&app, &have(&app, version)).map(|a| a.kind)
    }

    const FIX: &str = r#","fix":{"version":"v2","flaws":["CVE-2026-1"]}"#;
    const WAIT: &str =
        r#","pending":{"version":"v3","state":"waiting","ready":"2026-12-29T17:12:32Z"}"#;
    const BLOCKED: &str = r#","pending":{"version":"v3","state":"blocked"}"#;

    #[test]
    fn each_case_has_its_advice() {
        assert_eq!(kind("v2", "", "v2"), None);
        assert_eq!(kind("v2", "", "v1"), Some(Kind::Update));
        assert_eq!(kind("v2", FIX, "v1"), Some(Kind::Fix));
        assert_eq!(kind("v2.1", FIX, "v2"), Some(Kind::Update), "already safe");
        assert_eq!(kind("v2", WAIT, "v2"), Some(Kind::Wait));
        assert_eq!(kind("v2", BLOCKED, "v2"), Some(Kind::Blocked));
        assert_eq!(kind("v2", WAIT, "v1"), Some(Kind::Update), "take v2 first");
        assert_eq!(kind("v2", WAIT, "v3"), None, "the user has it already");
        assert_eq!(
            kind("v2", r#","pending":{"version":"v3","state":"new"}"#, "v2"),
            None
        );
    }

    #[test]
    fn an_advice_is_given_once() {
        let a = |kind, v: &str| {
            [(
                "org.x.App",
                Advice {
                    kind,
                    name: "App".into(),
                    version: v.into(),
                },
            )]
        };
        let first = a(Kind::Wait, "v3");
        let (news, told) = unsaid(&first, &Told::new());
        assert_eq!(news.len(), 1);
        assert!(unsaid(&first, &told).0.is_empty());
        let later = a(Kind::Update, "v3");
        assert_eq!(unsaid(&later, &told).0.len(), 1, "it is ready now");
        assert!(unsaid(&[], &told).1.is_empty(), "updated: forget it");
    }

    #[test]
    fn the_message_says_what_to_do() {
        let a = |kind, name: &str| Advice {
            kind,
            name: name.into(),
            version: "desktop-v1.2".into(),
        };
        assert!(message(&[]).is_none());
        let (title, text) = message(&[&a(Kind::Fix, "App")]).unwrap();
        assert_eq!(title, "Update App now");
        assert_eq!(text, "Version 1.2 fixes a known security flaw.");
        let many: Vec<_> = ["A", "B", "C", "D", "E"].map(|n| a(Kind::Update, n)).into();
        let (title, text) = message(&many.iter().collect::<Vec<_>>()).unwrap();
        assert_eq!(title, "5 apps can be updated");
        assert_eq!(text.lines().count(), 4);
        assert!(text.ends_with("and 2 more"));
        let two = [a(Kind::Wait, "A"), a(Kind::Blocked, "B")];
        let (title, _) = message(&two.iter().collect::<Vec<_>>()).unwrap();
        assert_eq!(title, "Wait before you update these apps");
    }

    /// Changes the task scheduler of this computer: run it by hand, with `--ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_takes_the_task_and_removes_it() {
        assert!(!enabled(), "the user has the task: leave it alone");
        set_enabled(true).unwrap();
        let on = enabled();
        set_enabled(false).unwrap();
        assert!(on && !enabled());
    }

    #[cfg(windows)]
    #[test]
    fn names_cannot_leave_their_place_in_the_xml() {
        let bad = windows_only::xml("<a href=\"x\">&'\u{1}");
        assert_eq!(bad, "&lt;a href=&quot;x&quot;&gt;&amp;&apos;");
        let task = windows_only::task_xml(std::path::Path::new(r"C:\a & b\rubigo.exe"));
        assert!(task.contains(r"<Command>C:\a &amp; b\rubigo.exe</Command>"));
    }

    #[test]
    fn short_drops_the_prefix_and_the_build_number() {
        for (long, want) in [
            ("4.0.2.263060742", "4.0.2"),
            ("desktop-v2.1", "2.1"),
            ("26.06", "26.06"),
            ("2026.11.2", "2026.11.2"),
            ("1.20261229", "1.20261229"),
            ("nightly", "nightly"),
        ] {
            assert_eq!(short(long), want);
        }
    }
}
