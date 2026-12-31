//! Ownership and access of the agent's data folder, C:\ProgramData\Keeprun.
//!
//! The agent runs as LocalSystem and reads and writes files there by path. ProgramData lets
//! every local user create files and folders, and a new folder inherits that. So a user who
//! is not allowed to use Keeprun could otherwise create the folder before the install, plant
//! files the agent then trusts, or point a log folder somewhere else with a junction. The
//! agent therefore gives the folder its own protected access list, owned by Administrators,
//! and removes anything in it that another user owns.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, LUID};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    LookupPrivilegeValueW, ACL, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// LocalSystem, Administrators and TrustedInstaller: the owners the agent's files may have.
const TRUSTED_OWNERS: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// Full control for LocalSystem and Administrators only, inherited by everything inside,
/// not inherited from ProgramData, and owned by Administrators.
const BASE_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// The string form of the SID that owns `path` (the link itself for a junction).
pub fn owner(path: &Path) -> Result<String> {
    let name = HSTRING::from(path.as_os_str());
    let mut sid = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out-pointers are valid; the descriptor is freed below with LocalFree.
    let err = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut sid),
            None,
            None,
            None,
            &mut sd,
        )
    };
    if err.is_err() {
        bail!("Cannot read the owner of {}: {err:?}", path.display());
    }
    let text = sid_string(sid);
    // SAFETY: sd was allocated by GetNamedSecurityInfoW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    text.with_context(|| format!("Cannot read the owner of {}", path.display()))
}

/// The account that owns `path`, as `DOMAIN\name`. None when Windows cannot name it.
pub fn owner_name(path: &Path) -> Option<String> {
    use windows::Win32::Security::{LookupAccountSidW, SID_NAME_USE};
    let name = HSTRING::from(path.as_os_str());
    let mut sid = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out-pointers are valid; the buffers are as long as the lengths passed, and the
    // descriptor that holds the SID is freed only after the lookup.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut sid),
            None,
            None,
            None,
            &mut sd,
        );
        if err.is_err() {
            return None;
        }
        let mut account = [0u16; 256];
        let mut domain = [0u16; 256];
        let (mut account_len, mut domain_len) = (account.len() as u32, domain.len() as u32);
        let mut kind = SID_NAME_USE::default();
        let found = LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(account.as_mut_ptr())),
            &mut account_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        found.ok()?;
        let account = String::from_utf16_lossy(&account[..account_len as usize]);
        let domain = String::from_utf16_lossy(&domain[..domain_len as usize]);
        Some(if domain.is_empty() {
            account
        } else {
            format!("{domain}\\{account}")
        })
    }
}

pub fn sid_string(sid: PSID) -> Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: sid is valid for the lifetime of its descriptor; text is freed with LocalFree.
    unsafe {
        ConvertSidToStringSidW(sid, &mut text)?;
        let s = text.to_string()?;
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(s)
    }
}

pub fn trusted_owner(sid: &str) -> bool {
    TRUSTED_OWNERS.contains(&sid)
}

/// A junction or symbolic link: the agent never creates one in its data folder.
fn is_link(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Enable a privilege the process token holds but has not switched on. LocalSystem and an
/// elevated administrator hold both used here.
fn enable_privilege(name: &str) -> Result<()> {
    // SAFETY: plain Win32 calls with valid out-pointers; the token handle is closed below.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )?;
        let mut luid = LUID::default();
        let wide = HSTRING::from(name);
        let r = LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wide.as_ptr()), &mut luid).and_then(
            |_| {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: luid,
                        Attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None)
            },
        );
        let _ = CloseHandle(token);
        r?;
    }
    Ok(())
}

/// Make `dir` owned by Administrators, with full control for LocalSystem and Administrators
/// only, no longer inheriting from ProgramData. Files inside that inherit pick up the change.
fn protect(dir: &Path) -> Result<()> {
    // Restore lets the owner be set to Administrators whoever owns the folder now, and
    // write the access list even if that owner denied everyone else.
    for p in ["SeRestorePrivilege", "SeTakeOwnershipPrivilege"] {
        enable_privilege(p).with_context(|| format!("Cannot enable {p}"))?;
    }
    let sddl = HSTRING::from(BASE_SDDL);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid SDDL and out-pointer; sd is freed with LocalFree after use.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
        let r = (|| -> Result<()> {
            let mut owner = PSID::default();
            let mut defaulted = Default::default();
            GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted)?;
            let mut present = Default::default();
            let mut dacl: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted)?;
            let name = HSTRING::from(dir.as_os_str());
            let err = SetNamedSecurityInfoW(
                PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                Some(owner),
                None,
                Some(dacl),
                None,
            );
            if err.is_err() {
                bail!("{err:?}");
            }
            Ok(())
        })();
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r.with_context(|| format!("Cannot restrict access to {}", dir.display()))
    }
}

/// Let `who` (a group or user name) read everything in `dir`, as the clients need for the
/// config file. Optional: a missing group is not an error.
fn grant_read(dir: &Path, who: &str) -> Result<()> {
    let o = std::process::Command::new(crate::job::system_tool("icacls.exe"))
        .arg(dir)
        .args(["/grant", &format!("{who}:(OI)(CI)RX")])
        .output()
        .context("Cannot run icacls")?;
    if !o.status.success() {
        bail!(
            "Cannot let {who} read {}: {}",
            dir.display(),
            String::from_utf8_lossy(&o.stdout).trim()
        );
    }
    Ok(())
}

/// What the agent itself creates at the top of its data folder. It acts on these only:
/// anything else is left alone, so a data folder moved by `data_dir` cannot cost an
/// administrator files that are not Keeprun's.
const OWN_FILES: [&str; 9] = [
    "agent.token",
    "agent.token.new",
    "config.toml",
    "keeprun.db",
    "keeprun.db-wal",
    "keeprun.db-shm",
    "keeprun.db-journal",
    "agent.log",
    "agent.log.1",
];
const LOGS: &str = "logs";

fn is_own(name: &str) -> bool {
    name.eq_ignore_ascii_case(LOGS) || OWN_FILES.iter().any(|f| f.eq_ignore_ascii_case(name))
}

/// The entries of `dir` that are not the agent's, by name.
fn foreign_entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !is_own(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect()
}

/// The agent's own entries in `dir` that it must not trust: links, and anything another
/// user owns. In `logs`, every app folder and what it holds. Children of a listed folder
/// are not listed separately.
pub fn untrusted_entries(dir: &Path, trusted: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let bad = |p: &Path| is_link(p) || !trusted(p);
    let mut out = vec![];
    for name in OWN_FILES.iter().copied().chain([LOGS]) {
        let p = dir.join(name);
        if std::fs::symlink_metadata(&p).is_ok() && bad(&p) {
            out.push(p);
        }
    }
    let logs = dir.join(LOGS);
    if !out.contains(&logs) {
        for app in std::fs::read_dir(&logs).into_iter().flatten().flatten() {
            let app = app.path();
            if bad(&app) {
                out.push(app);
                continue;
            }
            if !app.is_dir() {
                continue;
            }
            for f in std::fs::read_dir(&app).into_iter().flatten().flatten() {
                let f = f.path();
                if bad(&f) {
                    out.push(f);
                }
            }
        }
    }
    out.sort();
    out
}

/// Remove an untrusted entry: the link itself for a junction, the whole tree for a folder.
/// A config file is kept beside, renamed, so an administrator can see what was set aside.
fn set_aside(p: &Path) -> Result<()> {
    if is_link(p) {
        // Removes the link, never what it points at.
        return std::fs::remove_dir(p)
            .or_else(|_| std::fs::remove_file(p))
            .with_context(|| format!("Cannot remove the link {}", p.display()));
    }
    if p.is_dir() {
        return std::fs::remove_dir_all(p)
            .with_context(|| format!("Cannot remove {}", p.display()));
    }
    if p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
    {
        let mut to = p.as_os_str().to_owned();
        to.push(".untrusted");
        let _ = std::fs::remove_file(&to);
        return std::fs::rename(p, &to).with_context(|| format!("Cannot move {}", p.display()));
    }
    std::fs::remove_file(p).with_context(|| format!("Cannot remove {}", p.display()))
}

/// Secure a data folder: protect it, then remove what another user put among the agent's
/// files. Run at install and every time the service starts, before any file in it is read.
/// `readers` are the groups the clients run as. `own_folder` is true for Keeprun's folder in
/// ProgramData; a folder chosen with `data_dir` is changed only while it holds nothing but
/// Keeprun's files, and never at a drive root.
pub fn secure_data_dir(dir: &Path, readers: &[&str], own_folder: bool) -> Result<Vec<PathBuf>> {
    if dir.parent().is_none() {
        bail!(
            "The data folder {} is a drive root. Set data_dir to a folder of its own.",
            dir.display()
        );
    }
    std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    if is_link(dir) {
        bail!(
            "{} is a link to another folder. Remove it, then install Keeprun again.",
            dir.display()
        );
    }
    if !own_folder {
        let foreign = foreign_entries(dir);
        if !foreign.is_empty() {
            bail!(
                "The data folder {} holds files Keeprun did not create, such as {}. Set data_dir \
                 to an empty folder: Keeprun changes its access rights.",
                dir.display(),
                foreign[0].display()
            );
        }
    }
    // Links first: protecting the folder applies its access list to what is inside, and must
    // not reach through a junction to the folder it points at.
    let mut removed = vec![];
    for p in untrusted_entries(dir, &|_| true) {
        set_aside(&p)?;
        removed.push(p);
    }
    // From here on no other user can add anything.
    protect(dir)?;
    for p in untrusted_entries(dir, &|p| owner(p).is_ok_and(|s| trusted_owner(&s))) {
        set_aside(&p)?;
        removed.push(p);
    }
    for who in readers {
        grant_read(dir, who)?;
    }
    Ok(removed)
}

/// The SIDs that `path`'s access list allows anything: who may read the token file.
pub fn allowed_sids(path: &Path) -> Result<Vec<String>> {
    use windows::Win32::Security::{GetAce, ACCESS_ALLOWED_ACE, ACE_HEADER};
    let name = HSTRING::from(path.as_os_str());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: as in writable_by_everyone: ACEs are read within AceCount, sd freed at the end.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        if err.is_err() || dacl.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            bail!("Cannot read who may open {}: {err:?}", path.display());
        }
        let mut out = vec![];
        for i in 0..(*dacl).AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, i, &mut ace).is_err() {
                continue;
            }
            if (*(ace as *const ACE_HEADER)).AceType != 0 {
                continue;
            }
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            let sid = PSID(&allowed.SidStart as *const u32 as *mut _);
            if let Ok(s) = sid_string(sid) {
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        Ok(out)
    }
}

/// Groups that hold every signed-in user: Everyone, Authenticated Users, Users, Interactive.
const EVERYONE_GROUPS: [&str; 4] = ["S-1-1-0", "S-1-5-11", "S-1-5-32-545", "S-1-5-4"];

/// The first broad group whose ACE on `dir` itself lets it add or change files there, as
/// folders created under a drive root (`C:\apps`, `D:\apps`) allow. The agent runs what the
/// folder holds as LocalSystem, so such a folder lets any local user run code as LocalSystem.
pub fn writable_by_everyone(dir: &Path) -> Option<&'static str> {
    use windows::Win32::Security::{GetAce, ACCESS_ALLOWED_ACE, ACE_HEADER};
    const ACCESS_ALLOWED: u8 = 0;
    const INHERIT_ONLY: u8 = 0x08;
    // Add file, add folder, delete child, change permissions or owner, generic write or all.
    const WRITE: u32 = 0x2 | 0x4 | 0x40 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;
    let name = HSTRING::from(dir.as_os_str());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out-pointers are valid; ACEs are read only within AceCount and the
    // descriptor, which is freed at the end.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        if err.is_err() || dacl.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            return None;
        }
        let mut found = None;
        for i in 0..(*dacl).AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, i, &mut ace).is_err() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceType != ACCESS_ALLOWED || header.AceFlags & INHERIT_ONLY != 0 {
                continue;
            }
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            if allowed.Mask & WRITE == 0 {
                continue;
            }
            let sid = PSID(&allowed.SidStart as *const u32 as *mut _);
            if let Ok(s) = sid_string(sid) {
                if let Some(g) = EVERYONE_GROUPS.iter().find(|g| **g == s) {
                    found = Some(match *g {
                        "S-1-1-0" => "Everyone",
                        "S-1-5-11" => "Authenticated Users",
                        "S-1-5-32-545" => "Users",
                        _ => "Interactive",
                    });
                    break;
                }
            }
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_its_own_files_that_others_own_or_links() {
        let dir = std::env::temp_dir().join(format!("keeprun-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs/web")).unwrap();
        std::fs::write(dir.join("config.toml"), "").unwrap();
        std::fs::write(dir.join("keeprun.db-wal"), "").unwrap();
        std::fs::write(dir.join("logs/web/current.log"), "").unwrap();
        std::fs::write(dir.join("logs").join("web").join("built.json"), "").unwrap();
        // Not Keeprun's: never listed, whoever owns it.
        std::fs::create_dir_all(dir.join("backups")).unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let bad = |p: &Path| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            ["keeprun.db-wal", "built.json", "backups", "notes.txt"].contains(&n.as_str())
        };
        let found = untrusted_entries(&dir, &|p| !bad(p));
        assert_eq!(
            found,
            vec![
                dir.join("keeprun.db-wal"),
                dir.join("logs").join("web").join("built.json")
            ]
        );
        assert_eq!(foreign_entries(&dir).len(), 2);
        // A junction is untrusted whoever owns it, and removing it leaves the target.
        let target = dir.join("backups");
        std::fs::write(target.join("keep.txt"), "x").unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("logs").join("api"))
            .arg(&target)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "mklink /J failed");
        let found = untrusted_entries(&dir, &|_| true);
        assert_eq!(found, vec![dir.join("logs").join("api")]);
        set_aside(&dir.join("logs").join("api")).unwrap();
        assert!(target.join("keep.txt").is_file());
        assert!(!dir.join("logs").join("api").exists());
        // A planted config is renamed, not deleted.
        set_aside(&dir.join("config.toml")).unwrap();
        assert!(dir.join("config.toml.untrusted").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_drive_roots_and_folders_with_other_files() {
        assert!(secure_data_dir(Path::new(r"C:\"), &[], false).is_err());
        let dir = std::env::temp_dir().join(format!("keeprun-acl-mixed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("reports")).unwrap();
        let e = secure_data_dir(&dir, &[], false).unwrap_err().to_string();
        assert!(e.contains("did not create"), "{e}");
        assert!(dir.join("reports").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs an elevated terminal: `cargo test -p keeprun-agent -- --ignored elevated`.
    /// A junction under logs pointing at a sentinel folder is removed before the folder is
    /// protected, the sentinel's access list is untouched, and the folder ends up owned by
    /// Administrators with a protected list.
    #[test]
    #[ignore]
    fn elevated_protects_without_reaching_through_junctions() {
        let base = std::env::temp_dir().join(format!("keeprun-acl-elev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("data");
        let sentinel = base.join("sentinel");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(&sentinel).unwrap();
        let acl = |p: &Path| {
            let o = std::process::Command::new("icacls")
                .arg(p)
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).replace(&p.display().to_string(), "")
        };
        let before = acl(&sentinel);
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("logs").join("web"))
            .arg(&sentinel)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok);
        let removed = secure_data_dir(&dir, &[], true).unwrap();
        assert_eq!(removed, vec![dir.join("logs").join("web")]);
        assert_eq!(acl(&sentinel), before);
        assert_eq!(owner(&dir).unwrap(), "S-1-5-32-544");
        let after = acl(&dir);
        assert!(!after.contains("(I)"), "{after}");
        assert!(
            after.contains("NT AUTHORITY\\SYSTEM:(OI)(CI)(F)"),
            "{after}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn spots_folders_every_user_can_change() {
        let dir = std::env::temp_dir().join(format!("keeprun-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A profile's temp folder is the user's own.
        assert_eq!(writable_by_everyone(&dir), None);
        let ok = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/grant", "*S-1-5-11:(OI)(CI)M"])
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok);
        assert_eq!(writable_by_everyone(&dir), Some("Authenticated Users"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_the_owner_of_a_file() {
        let f = std::env::temp_dir().join(format!("keeprun-owner-{}", std::process::id()));
        std::fs::write(&f, "").unwrap();
        let sid = owner(&f).unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        let _ = std::fs::remove_file(&f);
        assert!(trusted_owner("S-1-5-18"));
        assert!(!trusted_owner("S-1-5-21-1-2-3-1001"));
    }
}
