//! Offering this program for PDF files on Windows. Everything is written in
//! the part of the registry that belongs to the current user: no
//! administrator rights, nothing changed for other accounts.
//!
//! Windows keeps the choice of the default program to the reader: a program
//! can only put itself on the list, then show where the choice is made.

use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Whether this system has file associations this program can set.
pub const AVAILABLE: bool = true;

/// Name of the program in the lists of Windows.
const APP_NAME: &str = "Lecteur PDF";
/// Name of "a PDF opened with this program" in the registry.
const PROG_ID: &str = "LecteurPDF.Document";
/// Key, under the root, where the program describes itself.
const APP_KEY: &str = "LecteurPDF";

/// Whether PDF files are offered this program, at the place it runs from.
pub fn is_registered() -> bool {
    Registration::current().is_some_and(|registration| registration.is_registered())
}

/// Puts this program on the list of those that open PDF files.
pub fn register() -> Result<(), String> {
    let registration = Registration::current().ok_or("emplacement du programme inconnu.")?;
    registration.register()?;
    tell_the_shell();
    Ok(())
}

/// Takes this program off that list.
pub fn unregister() -> Result<(), String> {
    let registration = Registration::current().ok_or("emplacement du programme inconnu.")?;
    registration.unregister()?;
    tell_the_shell();
    Ok(())
}

/// Opens the page of the Windows settings where the default program for a
/// kind of file is chosen, on this program when Windows can.
pub fn choose_default() {
    let page = wide(&format!(
        "ms-settings:defaultapps?registeredAppUser={}",
        APP_NAME.replace(' ', "%20")
    ));
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            page.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Explorer reads associations once: it has to be told they changed.
fn tell_the_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

struct Registration {
    /// Key of the current user everything goes under: `Software`, except in
    /// tests.
    root: String,
    program: PathBuf,
}

impl Registration {
    fn current() -> Option<Self> {
        Some(Self {
            root: "Software".into(),
            program: std::env::current_exe().ok()?,
        })
    }

    /// What Windows runs to open a file.
    fn command(&self) -> String {
        format!("\"{}\" \"%1\"", self.program.display())
    }

    fn document_key(&self) -> String {
        format!("{}\\Classes\\{PROG_ID}", self.root)
    }

    /// Where "Open with" looks a program up: under the name of its file.
    fn program_key(&self) -> Option<String> {
        let file = self.program.file_name()?.to_string_lossy();
        Some(format!("{}\\Classes\\Applications\\{file}", self.root))
    }

    fn offered_key(&self) -> String {
        format!("{}\\Classes\\.pdf\\OpenWithProgids", self.root)
    }

    fn is_registered(&self) -> bool {
        let command = format!("{}\\shell\\open\\command", self.document_key());
        read(&command, None).is_some_and(|command| command == self.command())
    }

    fn register(&self) -> Result<(), String> {
        let program = self.program_key().ok_or("emplacement du programme inconnu.")?;
        let (command, document) = (self.command(), self.document_key());
        let icon = format!("\"{}\",0", self.program.display());
        let capabilities = format!("{}\\{APP_KEY}\\Capabilities", self.root);

        let values: [(String, Option<&str>, &str); 10] = [
            // What a PDF opened with this program is.
            (document.clone(), None, "Document PDF"),
            (format!("{document}\\DefaultIcon"), None, &icon),
            (format!("{document}\\shell\\open\\command"), None, &command),
            // PDF files can be one.
            (self.offered_key(), Some(PROG_ID), ""),
            // The program, for "Open with".
            (program.clone(), Some("FriendlyAppName"), APP_NAME),
            (format!("{program}\\SupportedTypes"), Some(".pdf"), ""),
            (format!("{program}\\shell\\open\\command"), None, &command),
            // The program, for the "Default apps" page of the settings.
            (capabilities.clone(), Some("ApplicationName"), APP_NAME),
            (format!("{capabilities}\\FileAssociations"), Some(".pdf"), PROG_ID),
            (
                format!("{}\\RegisteredApplications", self.root),
                Some(APP_NAME),
                &capabilities,
            ),
        ];
        for (key, name, value) in values {
            write(&key, name, value).map_err(refused)?;
        }
        Ok(())
    }

    fn unregister(&self) -> Result<(), String> {
        delete_key(&self.document_key()).map_err(refused)?;
        // The key is shared with the other programs that open PDF files.
        delete_value(&self.offered_key(), PROG_ID).map_err(refused)?;
        if let Some(program) = self.program_key() {
            delete_key(&program).map_err(refused)?;
        }
        delete_key(&format!("{}\\{APP_KEY}", self.root)).map_err(refused)?;
        delete_value(&format!("{}\\RegisteredApplications", self.root), APP_NAME).map_err(refused)
    }
}

fn refused(code: u32) -> String {
    format!("Windows a refusé la modification (erreur {code}).")
}

/// An open registry key, closed when dropped.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn done(code: u32) -> Result<(), u32> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(code) }
}

/// What is already absent is deleted.
fn gone(code: u32) -> Result<(), u32> {
    if code == ERROR_FILE_NOT_FOUND { Ok(()) } else { done(code) }
}

/// Sets a text value of a key of the current user, created if needed.
/// Without `name`, the value is the one the key itself stands for.
fn write(key: &str, name: Option<&str>, value: &str) -> Result<(), u32> {
    let mut handle = null_mut();
    done(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            null(),
            &mut handle,
            null_mut(),
        )
    })?;
    let handle = Key(handle);
    let name = name.map(wide);
    let value = wide(value);
    done(unsafe {
        RegSetValueExW(
            handle.0,
            name.as_ref().map_or(null(), |name| name.as_ptr()),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * size_of::<u16>()) as u32,
        )
    })
}

fn read(key: &str, name: Option<&str>) -> Option<String> {
    let (key, name) = (wide(key), name.map(wide));
    let name = name.as_ref().map_or(null(), |name| name.as_ptr());
    let mut bytes = 0u32;
    let sized = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name, RRF_RT_REG_SZ, null_mut(), null_mut(), &mut bytes)
    };
    done(sized).ok()?;
    let mut text = vec![0u16; (bytes as usize).div_ceil(size_of::<u16>())];
    let filled = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    done(filled).ok()?;
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
    Some(String::from_utf16_lossy(&text[..end]))
}

/// Deletes a key of the current user with all it holds.
fn delete_key(key: &str) -> Result<(), u32> {
    gone(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) })
}

fn delete_value(key: &str, name: &str) -> Result<(), u32> {
    let mut handle = null_mut();
    let opened =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(key).as_ptr(), 0, KEY_SET_VALUE, &mut handle) };
    if opened == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    done(opened)?;
    let handle = Key(handle);
    gone(unsafe { RegDeleteValueW(handle.0, wide(name).as_ptr()) })
}

/// `text` as Windows takes it: UTF-16, ended by a zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs under a key of its own, where Windows does not look: nothing
    /// changes in what opens PDF files on this computer.
    #[test]
    fn registers_and_unregisters() {
        let root = format!("Software\\pdfreader-test-{}", std::process::id());
        let registration = Registration {
            root: root.clone(),
            program: PathBuf::from(r"C:\Programmes\Lecteur PDF\pdfreader.exe"),
        };
        assert!(!registration.is_registered());

        registration.register().unwrap();
        assert!(registration.is_registered());
        let command = r#""C:\Programmes\Lecteur PDF\pdfreader.exe" "%1""#;
        let value = |key: &str, name| read(&format!("{root}\\{key}"), name);
        assert_eq!(
            value("Classes\\LecteurPDF.Document\\shell\\open\\command", None).as_deref(),
            Some(command)
        );
        assert_eq!(
            value("Classes\\Applications\\pdfreader.exe\\shell\\open\\command", None).as_deref(),
            Some(command)
        );
        assert_eq!(
            value("Classes\\.pdf\\OpenWithProgids", Some(PROG_ID)).as_deref(),
            Some("")
        );
        assert_eq!(
            value("LecteurPDF\\Capabilities\\FileAssociations", Some(".pdf")).as_deref(),
            Some(PROG_ID)
        );
        assert_eq!(
            value("RegisteredApplications", Some(APP_NAME)),
            Some(format!("{root}\\LecteurPDF\\Capabilities"))
        );

        // Moved, the program is no longer what Windows would start.
        let moved = Registration {
            root: root.clone(),
            program: PathBuf::from(r"D:\pdfreader.exe"),
        };
        assert!(!moved.is_registered());

        // What another program wrote next to it stays.
        write(&registration.offered_key(), Some("Autre.Document"), "").unwrap();
        registration.unregister().unwrap();
        assert!(!registration.is_registered());
        assert_eq!(value("Classes\\LecteurPDF.Document", None), None);
        assert_eq!(value("Classes\\Applications\\pdfreader.exe", Some("FriendlyAppName")), None);
        assert_eq!(value("LecteurPDF\\Capabilities", Some("ApplicationName")), None);
        assert_eq!(value("RegisteredApplications", Some(APP_NAME)), None);
        assert_eq!(value("Classes\\.pdf\\OpenWithProgids", Some(PROG_ID)), None);
        assert_eq!(
            value("Classes\\.pdf\\OpenWithProgids", Some("Autre.Document")).as_deref(),
            Some("")
        );
        // Twice is as good as once.
        registration.unregister().unwrap();

        delete_key(&root).unwrap();
        assert_eq!(value("Classes\\.pdf\\OpenWithProgids", Some("Autre.Document")), None);
    }
}
