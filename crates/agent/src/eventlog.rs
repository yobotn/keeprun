//! The Windows Event Log: an app that does not run is an error in the Application log, where
//! monitoring tools look, with the source "Keeprun". Only the installed service writes there.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::EventLog::{
    DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
};

const KEY: &str = r"SYSTEM\CurrentControlSet\Services\EventLog\Application\Keeprun";
/// Any id up to 1000 shows the text as it is, with the message file Windows brings.
const APP_FAILED: u32 = 1;

/// Name the message file, so Event Viewer shows the text alone.
pub fn install() -> std::io::Result<()> {
    let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).create_subkey(KEY)?;
    let file = winreg::RegValue {
        vtype: winreg::enums::RegType::REG_EXPAND_SZ,
        bytes: r"%SystemRoot%\System32\EventCreate.exe"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
            .into(),
    };
    key.set_raw_value("EventMessageFile", &file)?;
    key.set_value("TypesSupported", &7u32)
}

pub fn uninstall() {
    let _ = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).delete_subkey_all(KEY);
}

pub fn app_failed(text: &str) {
    let text = HSTRING::from(text);
    // SAFETY: the source is closed after use and the text outlives the call.
    unsafe {
        let Ok(source) = RegisterEventSourceW(PCWSTR::null(), w!("Keeprun")) else {
            return;
        };
        let lines = [PCWSTR(text.as_ptr())];
        let _ = ReportEventW(
            source,
            EVENTLOG_ERROR_TYPE,
            0,
            APP_FAILED,
            None,
            0,
            Some(&lines),
            None,
        );
        let _ = DeregisterEventSource(source);
    }
}
