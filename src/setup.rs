//! Runs the setup programs of Windows, one at a time and to their end: MSI packages, setup
//! programs (`.exe`) and winget. Says in words why one of them failed.

use std::path::Path;
#[cfg(windows)]
use std::sync::Arc;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};

use crate::install::{Event, Report};

/// msiexec: another installation runs.
#[cfg(any(windows, test))]
const MSI_BUSY: i32 = 1618;
/// winget: another installation runs (INSTALL_IN_PROGRESS).
pub const WINGET_BUSY: i32 = 0x8A15_0102_u32 as i32;

/// The user said no, or closed the wizard: another installer must not start in its place.
#[derive(Debug)]
pub struct Stopped(pub String);

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stopped {}

/// Rubigo does not know whether the app was installed: never say that it was. Another installer must
/// not start over it either.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug)]
pub struct Unsure(pub String);

impl std::fmt::Display for Unsure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unsure {}

fn cancelled() -> anyhow::Error {
    Stopped("the installation was cancelled; nothing was changed".into()).into()
}

/// Windows runs one installation at a time. While `run` answers `busy`, wait and run it again,
/// for ten minutes at most.
pub fn when_free(
    busy: i32,
    pause: Duration,
    report: Report,
    mut run: impl FnMut() -> Result<Option<i32>>,
) -> Result<Option<i32>> {
    for _ in 0..60 {
        let code = run()?;
        if code != Some(busy) {
            return Ok(code);
        }
        report(Event::Log(
            "Windows is busy with another installation; waiting for it to finish".into(),
        ));
        std::thread::sleep(pause);
    }
    run()
}

/// Installs a Windows package without its wizard: Windows shows a progress bar, and asks for
/// permission when the package needs it. Returns once the package is installed.
/// `everyone`: the copy in place serves all the users of this computer. Many packages refuse an
/// update that does not say so.
#[cfg(windows)]
pub fn install_msi(msi: &Path, everyone: bool, report: Report) -> Result<()> {
    use anyhow::Context;
    report(Event::Log(
        "Installing; Windows may ask for your permission".into(),
    ));
    report(Event::Progress(None));
    let log = msi.with_extension("log");
    let code = when_free(MSI_BUSY, Duration::from_secs(10), report, || {
        let mut cmd = std::process::Command::new("msiexec");
        cmd.arg("/i").arg(msi).args(["/passive", "/norestart"]);
        if everyone {
            cmd.arg("ALLUSERS=1");
        }
        // Only the error messages: the exit code alone does not say what is wrong.
        let status = cmd.arg("/le").arg(&log).status();
        Ok(status.context("starting msiexec")?.code())
    })?;
    let reason = std::fs::read(&log).ok().and_then(|b| msi_reason(&b));
    let _ = std::fs::remove_file(&log);
    msi_result(code, reason)
}

#[cfg(not(windows))]
pub fn install_msi(_: &Path, _: bool, _: Report) -> Result<()> {
    bail!("a Windows package needs Windows")
}

/// The first message in an error log of msiexec (UTF-16, between "===" lines).
#[cfg(any(windows, test))]
fn msi_reason(log: &[u8]) -> Option<String> {
    let units: Vec<u16> = log
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("==="))
        .map(str::to_owned)
}

/// 1641 and 3010 mean installed, with a restart of Windows still to do.
#[cfg(any(windows, test))]
fn msi_result(code: Option<i32>, reason: Option<String>) -> Result<()> {
    match (code, reason) {
        (Some(0 | 1641 | 3010), _) => Ok(()),
        (Some(1602), _) => Err(cancelled()),
        (Some(MSI_BUSY), _) => {
            bail!("Windows is still busy with another installation; try again after it")
        }
        (Some(code), Some(why)) => bail!("{why} (msiexec error {code})"),
        (Some(code), None) => {
            bail!("Windows could not install the package (msiexec error {code})")
        }
        (None, _) => bail!("the installation was interrupted"),
    }
}

/// Does this line of winget say that the installer ended because the user said no? winget writes the
/// exit code of the installer at the end of a line, in the language of Windows.
pub fn refused(line: &str) -> bool {
    let last = line.split_whitespace().last().unwrap_or_default();
    // Windows, Windows Installer, then the first one again as a HRESULT.
    ["1223", "1602", "2147943623"].contains(&last)
}

/// What the exit code of `winget install` means. `refused`: one of its lines says so.
pub fn winget_result(code: Option<i32>, refused: bool) -> Result<()> {
    let Some(code) = code else {
        bail!("the installation was interrupted");
    };
    match code as u32 {
        // The last two: installed, with a restart of Windows still to do.
        0 | 0x8A15_0109 | 0x8A15_010B => Ok(()),
        0x8A15_008E => bail!(
            "the new version uses another kind of setup program and cannot replace the old one: \
             remove the app, then install it again"
        ),
        0x8A15_0101 | 0x8A15_0103 | 0x8A15_0111 => {
            bail!("the app is open: close it, then update it again")
        }
        0x8A15_0102 => bail!("Windows is still busy with another installation; try again after it"),
        0x8A15_010A => bail!("restart Windows, then update it again"),
        // The second one is the answer of Windows when its permission is refused.
        0x8A15_010C | 0x8007_04C7 => Err(cancelled()),
        // The installer that winget started ended with an error.
        0x8A15_0006 if refused => Err(cancelled()),
        code => bail!("winget failed (error {code:#010x}); the log says more"),
    }
}

/// The tool a setup program was made with.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Maker {
    Nsis,
    Inno,
    Unknown,
}

#[cfg(any(windows, test))]
impl Maker {
    fn of(setup: &[u8]) -> Self {
        let has = |mark: &[u8]| setup.windows(mark.len()).any(|w| w == mark);
        if has(b"Nullsoft.NSIS.exehead") || has(b"NullsoftInst") {
            Self::Nsis
        } else if has(b"JR.Inno.Setup") {
            Self::Inno
        } else {
            Self::Unknown
        }
    }

    /// The arguments that make its setup programs work without their wizard.
    fn silent_args(self) -> Option<&'static str> {
        match self {
            Self::Nsis => Some("/S"),
            Self::Inno => Some("/SILENT /SUPPRESSMSGBOXES /NORESTART"),
            Self::Unknown => None,
        }
    }
}

/// The start of a setup program. The mark of its maker is there, in the small program that comes
/// before what it installs.
#[cfg(any(windows, test))]
fn head_of(setup: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(setup)?
        .take(8 << 20)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// What Windows shows of an installation that just ended.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Proof {
    Nothing,
    /// The program of the app is another file, but the list of Windows is the same. It may be half
    /// done, or the maker forgets to write the new version.
    Files,
    /// The list of Windows has a new entry, or the one of the app changed.
    Listed,
}

/// Runs a setup program and waits for its end: the next one must not open over it. An update
/// keeps the choices of the first installation, so its wizard is skipped when possible.
/// A good exit code is not enough: some setups leave the work to a second program, or answer 0
/// when the user cancels. So `proof` tells what Windows sees.
#[cfg(windows)]
pub fn run_exe(
    setup: &Path,
    update: bool,
    proof: &dyn Fn() -> Proof,
    report: Report,
) -> Result<()> {
    let maker = Maker::of(&head_of(setup)?);
    let args = maker.silent_args().filter(|_| update);
    report(Event::Log(
        match args {
            Some(_) => "Installing; Windows may ask for your permission",
            None => "Opening the installer; follow its steps to finish",
        }
        .into(),
    ));
    report(Event::Progress(None));
    let stop = Arc::new(AtomicBool::new(false));
    report(Event::Waiting(stop.clone()));
    match run_and_wait(setup, args.unwrap_or_default(), &stop)? {
        End::Code(code) => exe_result(maker, code)?,
        End::Unknown => {}
        End::LeftOpen => {
            return Err(Unsure(format!(
                "Rubigo stopped waiting for the setup program. {NEXT}"
            ))
            .into());
        }
    }
    report(Event::Log("Looking for the change in Windows".into()));
    proven(proof, 30, Duration::from_secs(1), &stop)
}

/// What the user can do about an app that Rubigo is not sure of.
#[cfg(any(windows, test))]
const NEXT: &str = "If its window is still open, finish its steps: Rubigo will see the new version. \
                    Otherwise, try again.";

/// Looks for the proof of an installation, `tries` times at most or until `stop`.
#[cfg(any(windows, test))]
fn proven(proof: &dyn Fn() -> Proof, tries: u32, pause: Duration, stop: &AtomicBool) -> Result<()> {
    let mut seen = proof();
    for _ in 1..tries {
        if seen == Proof::Listed || stop.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(pause);
        seen = proof();
    }
    if seen == Proof::Nothing {
        return Err(Unsure(format!(
            "The setup program ended, but Windows shows no change for this app. {NEXT}"
        ))
        .into());
    }
    Ok(())
}

/// What the exit code of a setup program means. Nothing says why it is not zero, but the user saw
/// its window. When in doubt it is a no: another installer must not start after a no, while after
/// a breakdown the user can still try again.
#[cfg(any(windows, test))]
fn exe_result(maker: Maker, code: u32) -> Result<()> {
    // The errors of Windows that end a program. The last one: its console was closed.
    let crash = (0xC000_0000..=0xCFFF_FFFF).contains(&code) && code != 0xC000_013A;
    match (maker, code) {
        (_, 0 | 1641 | 3010) => Ok(()),
        // Windows Installer, then Windows itself: the user said no.
        (_, 1602 | 1223 | 0x8007_04C7) => Err(cancelled()),
        _ if crash => bail!("the setup program crashed (error {code:#010x})"),
        // The other errors of Windows Installer, that a setup program hands on.
        (_, 1601..=1654) => bail!("Windows could not install the app (error {code})"),
        // Inno Setup lists its codes: 2 and 5 are the user, the others a breakdown.
        (Maker::Inno, 1 | 3 | 4 | 6..=8) => bail!("the setup program failed (code {code})"),
        _ => Err(Stopped(format!(
            "the setup program stopped before the end (code {code})"
        ))
        .into()),
    }
}

/// How the wait for a program ended.
#[cfg(windows)]
#[derive(Debug, PartialEq)]
enum End {
    Code(u32),
    /// Windows did not say which program to wait for.
    Unknown,
    /// The user does not want to wait any more. The program still runs.
    LeftOpen,
}

/// Starts a program as the Explorer does, so that Windows can ask for permission, and waits for
/// its end or for `stop`.
#[cfg(windows)]
fn run_and_wait(program: &Path, args: &str, stop: &AtomicBool) -> Result<End> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    let args: Vec<u16> = args.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: `info` is complete, and both strings end with a zero and outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        // SAFETY: reads the error of the call just above, on the same thread.
        match unsafe { GetLastError() } {
            ERROR_CANCELLED => return Err(cancelled()),
            code => bail!(
                "Windows could not start {} (error {code})",
                program.display()
            ),
        }
    }
    if info.hProcess.is_null() {
        return Ok(End::Unknown);
    }
    let mut code = 0;
    // SAFETY: SEE_MASK_NOCLOSEPROCESS gives us this handle; it is closed once, after its last use.
    unsafe {
        let mut open = true;
        while open && !stop.load(Ordering::Relaxed) {
            open = WaitForSingleObject(info.hProcess, 200) == WAIT_TIMEOUT;
        }
        let known = GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        Ok(match (open, known) {
            (true, _) => End::LeftOpen,
            (false, true) => End::Code(code),
            (false, false) => End::Unknown,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msi_counts_as_installed_only_when_windows_says_so() {
        for ok in [0, 1641, 3010] {
            assert!(msi_result(Some(ok), None).is_ok(), "{ok}");
        }
        for ko in [Some(1602), Some(1603), Some(MSI_BUSY), Some(1620), None] {
            assert!(msi_result(ko, None).is_err(), "{ko:?}");
        }
    }

    #[test]
    fn a_failed_msi_says_why() {
        let log = "\u{feff}=== Logging started: 30.12.2026 ===\r\nThis app is already installed \
                   for everyone.\r\n=== Logging stopped: 30.12.2026 ===\r\n";
        let log: Vec<u8> = log.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let e = msi_result(Some(1603), msi_reason(&log)).unwrap_err();
        assert_eq!(
            e.to_string(),
            "This app is already installed for everyone. (msiexec error 1603)"
        );
        assert_eq!(msi_reason(b""), None);
    }

    #[test]
    fn a_busy_windows_is_asked_again() {
        let mut codes = [1618, 1618, 0].into_iter();
        let code = when_free(MSI_BUSY, Duration::ZERO, &|_| {}, || Ok(codes.next()));
        assert_eq!(code.unwrap(), Some(0));
    }

    #[test]
    fn a_windows_that_stays_busy_ends_the_wait() {
        let code = when_free(MSI_BUSY, Duration::ZERO, &|_| {}, || Ok(Some(MSI_BUSY)));
        assert_eq!(code.unwrap(), Some(MSI_BUSY));
    }

    #[test]
    fn another_failure_is_not_tried_again() {
        let mut runs = 0;
        let code = when_free(MSI_BUSY, Duration::ZERO, &|_| {}, || {
            runs += 1;
            Ok(Some(1603))
        });
        assert_eq!((code.unwrap(), runs), (Some(1603), 1));
    }

    #[test]
    fn winget_codes_become_words() {
        let say = |code: u32| winget_result(Some(code as i32), false).map_err(|e| e.to_string());
        assert_eq!(say(0), Ok(()));
        assert_eq!(say(0x8A15_0109), Ok(()));
        assert_eq!(say(0x8A15_010B), Ok(()));
        let e = say(0x8A15_008E).unwrap_err();
        assert!(e.contains("install it again"), "{e}");
        let e = say(0x8A15_FFFF).unwrap_err();
        assert!(e.contains("0x8a15ffff"), "{e}");
        assert!(winget_result(None, false).is_err());
    }

    #[test]
    fn a_no_is_told_from_a_failure() {
        let no = |r: Result<()>| r.unwrap_err().is::<Stopped>();
        assert!(no(msi_result(Some(1602), None)));
        assert!(!no(msi_result(Some(1603), None)));
        let winget = |code: u32, refused| no(winget_result(Some(code as i32), refused));
        assert!(winget(0x8A15_010C, false));
        assert!(!winget(0x8A15_0101, false));
        // winget gives the answer of Windows itself when the user refuses its permission.
        assert!(winget(0x8007_04C7, false));
        // It gives this code for every installer that fails: only its words tell a no.
        assert!(winget(0x8A15_0006, true) && !winget(0x8A15_0006, false));
        // What each maker answers when the wizard is closed.
        for (maker, code) in [
            (Maker::Nsis, 1),
            (Maker::Nsis, 2),
            (Maker::Inno, 2),
            (Maker::Inno, 5),
        ] {
            assert!(no(exe_result(maker, code)), "{maker:?} {code}");
        }
        for maker in [Maker::Nsis, Maker::Inno, Maker::Unknown] {
            for code in [1602, 1223, 0x8007_04C7, 0xC000_013A, u32::MAX] {
                assert!(no(exe_result(maker, code)), "{maker:?} {code:#x}");
            }
            for code in [0, 1641, 3010] {
                assert!(exe_result(maker, code).is_ok(), "{maker:?} {code}");
            }
        }
        // Nobody knows what it means: no other installer starts.
        assert!(no(exe_result(Maker::Unknown, 7)));
    }

    #[test]
    fn winget_says_the_code_of_the_installer_at_the_end_of_a_line() {
        for line in [
            "Installer failed with exit code: 1223",
            "Le programme d'installation a échoué avec le code de sortie : 1602",
            "Installer failed with exit code: 2147943623",
        ] {
            assert!(refused(line), "{line}");
        }
        for line in [
            "",
            "Installer failed with exit code: 1603",
            "  1223 KB / 1602 KB",
            "Downloading https://example.org/1223",
        ] {
            assert!(!refused(line), "{line}");
        }
    }

    #[test]
    fn only_what_windows_shows_proves_an_installation() {
        let ask = |answers: &[Proof], stop: bool| {
            let n = std::cell::Cell::new(0);
            let proof = || {
                n.set(n.get() + 1);
                answers[(n.get() - 1).min(answers.len() - 1)]
            };
            let result = proven(&proof, 3, Duration::ZERO, &AtomicBool::new(stop));
            (result, n.get())
        };
        use Proof::{Files, Listed, Nothing};
        // The second program needs some time.
        for (answers, asked) in [(&[Listed][..], 1), (&[Nothing, Files, Listed], 3)] {
            let (result, n) = ask(answers, false);
            assert!(result.is_ok() && n == asked, "{answers:?}");
        }
        // The version that Windows lists never changes: accepted, but only after the whole wait.
        let (result, n) = ask(&[Files], false);
        assert!(result.is_ok() && n == 3);
        let (result, n) = ask(&[Nothing], false);
        let e = result.unwrap_err();
        assert!(e.is::<Unsure>() && n == 3, "{e}");
        assert!(e.to_string().contains("no change"), "{e}");
        // The user does not want to wait.
        let (result, n) = ask(&[Nothing], true);
        assert!(result.is_err() && n == 1);
    }

    #[test]
    fn a_setup_that_breaks_down_did_not_say_no() {
        // A crash, a missing DLL, then two errors of Windows Installer.
        for code in [0xC000_0005, 0xC000_0135, 1603, 1618] {
            let e = exe_result(Maker::Unknown, code).unwrap_err();
            assert!(!e.is::<Stopped>(), "{code:#x}");
        }
        for code in [1, 3, 4, 6, 7, 8] {
            let e = exe_result(Maker::Inno, code).unwrap_err();
            assert!(!e.is::<Stopped>(), "Inno {code}");
        }
    }

    #[test]
    fn the_wizard_is_skipped_only_for_known_setups() {
        let args = |setup| Maker::of(setup).silent_args();
        assert_eq!(args(b"MZ..Nullsoft.NSIS.exehead.."), Some("/S"));
        assert_eq!(args(b"MZ..NullsoftInst.."), Some("/S"));
        assert!(args(b"MZ..JR.Inno.Setup..").is_some_and(|a| a.starts_with("/SILENT")));
        assert_eq!(args(b"MZ another setup"), None);
    }

    #[test]
    fn the_mark_of_the_maker_is_looked_for_at_the_start_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("setup.exe");
        let mark = b"JR.Inno.Setup";
        for (at, found) in [(300 << 10, true), (9 << 20, false)] {
            let mut setup = vec![0; at];
            setup.extend(mark);
            std::fs::write(&file, &setup).unwrap();
            let maker = Maker::of(&head_of(&file).unwrap());
            assert_eq!(maker == Maker::Inno, found, "{at}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_windows_package_is_refused_elsewhere() {
        assert!(install_msi(Path::new("a.msi"), false, &|_| {}).is_err());
    }

    /// Two small programs of Windows, that end at once.
    #[cfg(windows)]
    #[test]
    fn a_setup_counts_only_when_it_ends_well() {
        let run = |name, proof| {
            let setup = Path::new(r"C:\Windows\System32").join(name);
            // Nobody waits for the proof in this test.
            let hurry = |ev: Event| {
                if let Event::Waiting(stop) = ev {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(5));
                        stop.store(true, Ordering::Relaxed);
                    });
                }
            };
            run_exe(&setup, true, &move || proof, &hurry)
        };
        // It answers 0 and installs nothing.
        let e = run("hostname.exe", Proof::Nothing).unwrap_err();
        assert!(e.to_string().contains("no change"), "{e}");
        run("hostname.exe", Proof::Listed).unwrap();
        // Without arguments, it answers 2.
        let e = run("findstr.exe", Proof::Listed).unwrap_err();
        assert!(e.is::<Stopped>());
        assert!(e.to_string().contains("(code 2)"), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn a_broken_msi_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let msi = dir.path().join("a b.msi");
        std::fs::write(&msi, b"not a package").unwrap();
        for everyone in [false, true] {
            let e = install_msi(&msi, everyone, &|_| {})
                .unwrap_err()
                .to_string();
            assert!(e.contains("1620"), "{e}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_program_is_waited_for() {
        let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
        let start = std::time::Instant::now();
        let stop = AtomicBool::new(false);
        let end = run_and_wait(cmd, "/c ping -n 3 127.0.0.1 >nul & exit 7", &stop).unwrap();
        assert_eq!(end, End::Code(7));
        assert!(start.elapsed() > Duration::from_secs(1));
    }

    /// A setup left open does not hold the next ones, and it is not stopped either.
    #[cfg(windows)]
    #[test]
    fn a_program_left_open_is_no_longer_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("end");
        let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
        let args = format!("/c ping -n 9 127.0.0.1 >nul & echo.>{}", file.display());
        let stop = AtomicBool::new(false);
        let start = std::time::Instant::now();
        let end = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_secs(1));
                stop.store(true, Ordering::Relaxed);
            });
            run_and_wait(cmd, &args, &stop).unwrap()
        });
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(end, End::LeftOpen);
        while !file.exists() {
            assert!(start.elapsed() < Duration::from_secs(40), "it was stopped");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
