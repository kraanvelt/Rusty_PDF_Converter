//! Opt-in per-user registration. Windows owns the user's default selection.
use crate::APP_NAME;
use anyhow::{Context, Result};
use std::{
    env, io,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::*, System::Registry::*, UI::Shell::*};

const PROGID: &str = "RustyPDFConverter.PDF";
const CLASS: &str = r"Software\Classes\RustyPDFConverter.PDF";
const CAPS: &str = r"Software\RustyPDFConverter\Capabilities";
const OPEN_WITH: &str = r"Software\Classes\.pdf\OpenWithProgids";
const REGISTERED: &str = r"Software\RegisteredApplications";
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn write(key: &str, field: &str, data: Option<&str>) -> Result<()> {
    let key = wide(key);
    let field = wide(field);
    let value = data.map(wide);
    let mut handle = null_mut();
    unsafe {
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut handle,
            null_mut(),
        );
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as _).into());
        }
        let rc = match value {
            Some(bytes) => RegSetValueExW(
                handle,
                field.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr().cast(),
                (bytes.len() * 2) as u32,
            ),
            None => RegSetValueExW(handle, field.as_ptr(), 0, REG_NONE, null(), 0),
        };
        RegCloseKey(handle);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as _).into());
        }
    }
    Ok(())
}

fn command() -> Result<String> {
    Ok(format!(
        r#""{}" --read "%1""#,
        env::current_exe()?.display()
    ))
}
pub fn register() -> Result<()> {
    let icon = format!(r#""{}",0"#, env::current_exe()?.display());
    write(CLASS, "", Some("Rusty PDF Converter document"))?;
    write(&format!(r"{CLASS}\DefaultIcon"), "", Some(&icon))?;
    write(
        &format!(r"{CLASS}\shell\open\command"),
        "",
        Some(&command()?),
    )?;
    write(CAPS, "ApplicationName", Some(APP_NAME))?;
    write(
        CAPS,
        "ApplicationDescription",
        Some("Read, convert and export PDF files."),
    )?;
    write(CAPS, "ApplicationIcon", Some(&icon))?;
    write(&format!(r"{CAPS}\FileAssociations"), ".pdf", Some(PROGID))?;
    write(OPEN_WITH, PROGID, None)?;
    write(REGISTERED, APP_NAME, Some(CAPS))?;
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    Ok(())
}

pub fn unregister() -> Result<()> {
    // A different portable copy may have been registered since this one.
    let expected = command()?;
    let mut buf = vec![0u16; 32768];
    let mut size = (buf.len() * 2) as u32;
    let key = wide(&format!(r"{CLASS}\shell\open\command"));
    unsafe {
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        );
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as _).into());
        }
        let stored = String::from_utf16(&buf[..(size as usize / 2).saturating_sub(1)])?;
        anyhow::ensure!(
            stored.eq_ignore_ascii_case(&expected),
            "A different copy is registered"
        );
        for (key, value) in [(REGISTERED, APP_NAME), (OPEN_WITH, PROGID)] {
            let rc =
                RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(value).as_ptr());
            if !matches!(
                rc,
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND
            ) {
                return Err(io::Error::from_raw_os_error(rc as _))
                    .context("Cannot remove PDF registration");
            }
        }
        for key in [CAPS, CLASS] {
            let rc = RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr());
            if !matches!(
                rc,
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND
            ) {
                return Err(io::Error::from_raw_os_error(rc as _))
                    .context("Cannot remove PDF registration");
            }
        }
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null());
    }
    Ok(())
}
