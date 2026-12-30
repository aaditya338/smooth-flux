#![windows_subsystem = "windows"]

use std::{fs, path::Path, process::Command};
use windows::{
    core::{w, HSTRING},
    Win32::{
        System::Com::CoCreateGuid,
        UI::{Controls::*, WindowsAndMessaging::*},
    },
};

const SHELL: &[u8] = include_bytes!(concat!(env!("FLUX_BIN_DIR"), "/smooth-flux.exe"));
const TITLE: windows::core::PCWSTR = w!("Smooth Flux Setup");

fn choose() -> windows::core::Result<bool> {
    let install = TASKDIALOG_BUTTON { nButtonID: IDOK.0, pszButtonText: w!("Install") };
    let dialog = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: TITLE,
        pszMainInstruction: w!("Install Smooth Flux"),
        pszContent: w!("Install the Flux taskbar for your Windows account. Flux will start when setup finishes."),
        cButtons: 1,
        pButtons: &install,
        nDefaultButton: IDOK.0,
        cxWidth: 255,
        ..Default::default()
    };
    let mut button = 0;
    unsafe { TaskDialogIndirect(&dialog, Some(&mut button), None, None)? };
    Ok(button == IDOK.0)
}

fn stage(run: impl FnOnce(&Path) -> std::io::Result<bool>) -> windows::core::Result<bool> {
    let dir = std::env::temp_dir().join(format!("SmoothFlux-{:?}", unsafe { CoCreateGuid()? }));
    fs::create_dir(&dir)?;
    let shell = dir.join("smooth-flux.exe");
    let result = fs::write(&shell, SHELL).and_then(|_| run(&shell));
    let _ = fs::remove_file(shell);
    let _ = fs::remove_dir(dir);
    Ok(result?)
}

fn setup() -> windows::core::Result<()> {
    if !choose()? { return Ok(()) }
    // The shell owns registration, shortcuts, upgrades and installation error dialogs.
    if !stage(|exe| Ok(Command::new(exe).arg("--install").status()?.success()))? {
        std::process::exit(1);
    }
    Ok(())
}

fn main() {
    if let Err(e) = setup() {
        unsafe {
            MessageBoxW(None, &HSTRING::from(e.to_string()), TITLE, MB_OK | MB_ICONERROR);
        }
        std::process::exit(1);
    }
}

#[test]
fn stages_bundled_shell_and_cleans_up() {
    let mut path = None;
    stage(|exe| {
        path = Some(exe.to_owned());
        assert!(fs::read(exe)? == SHELL);
        Ok(true)
    })
    .unwrap();
    assert!(!path.unwrap().parent().unwrap().exists());
}
