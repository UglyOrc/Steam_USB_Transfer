//! Dua bahasa antarmuka: Indonesia dan Inggris. Keduanya ditulis berdampingan
//! di tempat dipakai, jadi tidak ada terjemahan yang bisa tertinggal.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Awalnya Indonesia; `main` menggantinya sesuai pengaturan.
static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set(english: bool) {
    ENGLISH.store(english, Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Relaxed)
}

pub fn tr(id: &'static str, en: &'static str) -> &'static str {
    if english() {
        en
    } else {
        id
    }
}

/// `format!` dalam bahasa yang dipilih.
macro_rules! trf {
    ($id:literal, $en:literal $(, $arg:expr)*) => {
        if $crate::lang::english() {
            format!($en $(, $arg)*)
        } else {
            format!($id $(, $arg)*)
        }
    };
}
pub(crate) use trf;
