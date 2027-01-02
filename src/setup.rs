//! Runs the setup programs of Windows, one at a time and to their end: MSI packages, setup
//! programs (`.exe`) and winget. Says in words why one of them failed.

use std::path::Path;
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

/// What the exit code of `winget install` means.
pub fn winget_result(code: Option<i32>) -> Result<()> {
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
        0x8A15_010C => Err(cancelled()),
        code => bail!("winget failed (error {code:#010x}); the log says more"),
    }
}

/// The arguments that make a setup program work without its wizard, when its maker is known.
#[cfg(any(windows, test))]
fn silent_args(setup: &[u8]) -> Option<&'static str> {
    let has = |mark: &[u8]| setup.windows(mark.len()).any(|w| w == mark);
    if has(b"Nullsoft.NSIS.exehead") || has(b"NullsoftInst") {
        Some("/S")
    } else if has(b"JR.Inno.Setup") {
        Some("/SILENT /SUPPRESSMSGBOXES /NORESTART")
    } else {
        None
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

/// Runs a setup program and waits for its end: the next one must not open over it. An update
/// keeps the choices of the first installation, so its wizard is skipped when possible.
/// False when Windows does not tell which program to wait for.
#[cfg(windows)]
pub fn run_exe(setup: &Path, update: bool, report: Report) -> Result<bool> {
    let args = silent_args(&head_of(setup)?).filter(|_| update);
    report(Event::Log(
        match args {
            Some(_) => "Installing; Windows may ask for your permission",
            None => "Opening the installer; follow its steps to finish",
        }
        .into(),
    ));
    report(Event::Progress(None));
    match run_and_wait(setup, args.unwrap_or_default())? {
        None => Ok(false),
        Some(code) => exe_result(code).map(|()| true),
    }
}

/// What the exit code of a setup program means. Nothing says why it is not zero, but the user saw
/// its window.
#[cfg(any(windows, test))]
fn exe_result(code: u32) -> Result<()> {
    match code {
        0 | 1641 | 3010 => Ok(()),
        code => Err(Stopped(format!(
            "the setup program stopped before the end (code {code})"
        ))
        .into()),
    }
}

/// Starts a program as the Explorer does, so that Windows can ask for permission. Its exit code.
#[cfg(windows)]
fn run_and_wait(program: &Path, args: &str) -> Result<Option<u32>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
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
        return Ok(None);
    }
    let mut code = 0;
    // SAFETY: SEE_MASK_NOCLOSEPROCESS gives us this handle; it is closed once, after its last use.
    let known = unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        let known = GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        known
    };
    Ok((known != 0).then_some(code))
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
        let say = |code: u32| winget_result(Some(code as i32)).map_err(|e| e.to_string());
        assert_eq!(say(0), Ok(()));
        assert_eq!(say(0x8A15_0109), Ok(()));
        assert_eq!(say(0x8A15_010B), Ok(()));
        let e = say(0x8A15_008E).unwrap_err();
        assert!(e.contains("install it again"), "{e}");
        let e = say(0x8A15_FFFF).unwrap_err();
        assert!(e.contains("0x8a15ffff"), "{e}");
        assert!(winget_result(None).is_err());
    }

    #[test]
    fn a_no_is_told_from_a_failure() {
        let no = |r: Result<()>| r.unwrap_err().is::<Stopped>();
        assert!(no(msi_result(Some(1602), None)));
        assert!(!no(msi_result(Some(1603), None)));
        assert!(no(winget_result(Some(0x8A15_010C_u32 as i32))));
        assert!(!no(winget_result(Some(0x8A15_0101_u32 as i32))));
        // winget gives the answer of Windows itself when the user refuses its permission.
        assert!(no(winget_result(Some(0x8007_04C7_u32 as i32))));
        // Inno Setup and NSIS answer 1, 2 or 5 when the wizard is closed.
        for code in [1, 2, 5] {
            assert!(no(exe_result(code)), "{code}");
        }
        assert!(exe_result(3010).is_ok());
    }

    #[test]
    fn a_setup_that_breaks_down_did_not_say_no() {
        // A crash, a missing DLL, then two errors of Windows Installer.
        for code in [0xC000_0005, 0xC000_0135, 1603, 1618] {
            assert!(!exe_result(code).unwrap_err().is::<Stopped>(), "{code:#x}");
        }
    }

    #[test]
    fn the_wizard_is_skipped_only_for_known_setups() {
        assert_eq!(silent_args(b"MZ..Nullsoft.NSIS.exehead.."), Some("/S"));
        assert!(silent_args(b"MZ..JR.Inno.Setup..").is_some_and(|a| a.starts_with("/SILENT")));
        assert_eq!(silent_args(b"MZ another setup"), None);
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
            let args = silent_args(&head_of(&file).unwrap());
            assert_eq!(args.is_some(), found, "{at}");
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
        let run = |name| run_exe(&Path::new(r"C:\Windows\System32").join(name), true, &|_| {});
        // It answers 0 and installs nothing.
        let e = run("hostname.exe").unwrap_err();
        assert!(e.to_string().contains("no change"), "{e}");
        // Without arguments, it answers 2.
        let e = run("findstr.exe").unwrap_err();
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
        let code = run_and_wait(cmd, "/c ping -n 3 127.0.0.1 >nul & exit 7").unwrap();
        assert_eq!(code, Some(7));
        assert!(start.elapsed() > Duration::from_secs(1));
    }
}
