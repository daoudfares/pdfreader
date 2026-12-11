//! Offering this program for PDF files is only written for Windows:
//! elsewhere the window does not propose it.

/// Whether this system has file associations this program can set.
pub const AVAILABLE: bool = false;

pub fn is_registered() -> bool {
    false
}

pub fn register() -> Result<(), String> {
    Err("non disponible sur ce système.".into())
}

pub fn unregister() -> Result<(), String> {
    Err("non disponible sur ce système.".into())
}

pub fn choose_default() {}
