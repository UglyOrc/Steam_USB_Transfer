//! Membaca instalasi Steam lokal: library, daftar game, dan manifest.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

const KEY: &str = r"Software\Valve\Steam";

#[derive(Clone, Debug)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    pub install_dir: String,
    pub size: u64,
    pub library: PathBuf,
    /// StateFlags == 4: terpasang penuh, tidak sedang di-update.
    pub ready: bool,
    /// SteamID64 akun yang memasang game (LastOwner).
    pub owner: Option<u64>,
}

impl Game {
    pub fn path(&self) -> PathBuf {
        self.library.join("steamapps").join("common").join(&self.install_dir)
    }

    pub fn manifest_path(&self) -> PathBuf {
        manifest_path(&self.library, self.appid)
    }
}

pub fn manifest_path(library: &Path, appid: u32) -> PathBuf {
    library.join("steamapps").join(format!("appmanifest_{appid}.acf"))
}

pub fn steam_dir() -> Option<PathBuf> {
    let path: String = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(KEY)
        .ok()?
        .get_value("SteamPath")
        .ok()?;
    let path = PathBuf::from(path.replace('/', "\\"));
    path.is_dir().then_some(path)
}

fn registry_number(key: &str, name: &str) -> u32 {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(key).and_then(|k| k.get_value(name)).unwrap_or(0)
}

/// Proses Steam yang sedang berjalan. Hanya dipantau, tidak pernah dimatikan paksa.
struct Client(HANDLE);

impl Client {
    fn running() -> Option<Self> {
        let pid = registry_number(&format!(r"{KEY}\ActiveProcess"), "pid");
        if pid == 0 {
            return None;
        }
        // SAFETY: handle diperiksa, dan ditutup oleh Drop.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let client = Client(handle);
        // Nomor proses dipakai ulang oleh Windows, jadi pastikan ini memang Steam.
        let is_steam = client.image().is_some_and(|p| p.to_lowercase().ends_with(r"\steam.exe"));
        (is_steam && !client.exited(Duration::ZERO)).then_some(client)
    }

    fn image(&self) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `len` berisi ukuran buffer.
        let ok = unsafe { QueryFullProcessImageNameW(self.0, 0, buf.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn exited(&self, timeout: Duration) -> bool {
        // SAFETY: handle masih terbuka dan punya hak SYNCHRONIZE.
        unsafe { WaitForSingleObject(self.0, timeout.as_millis() as u32) != WAIT_TIMEOUT }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: handle milik struct ini dan hanya ditutup sekali.
        unsafe { CloseHandle(self.0) };
    }
}

/// SteamID64 dari nomor akun di registry (akun perorangan, Steam publik).
fn steam_id(account: u32) -> Option<u64> {
    (account != 0).then_some(0x0110_0001_0000_0000 | account as u64)
}

/// Akun yang sedang login di PC ini, menurut catatan yang ditulis Steam sendiri.
/// Hanya dibaca: proses Steam tidak disentuh, sesuai Steam Subscriber Agreement
/// bagian 4 yang melarang software lain mencampuri jalannya Steam.
pub fn account() -> io::Result<u64> {
    Client::running()
        .and_then(|_| steam_id(registry_number(&format!(r"{KEY}\ActiveProcess"), "ActiveUser")))
        .ok_or_else(|| io::Error::other("Steam belum terbuka atau belum login di PC ini. Buka Steam, login, lalu coba lagi."))
}

/// Ada game Steam yang sedang dimainkan di PC ini.
pub fn game_running() -> bool {
    registry_number(KEY, "RunningAppID") != 0 && Client::running().is_some()
}

/// Tutup Steam dengan opsi resminya (`-shutdown`), lalu buka lagi.
pub fn restart() -> Result<(), String> {
    let exe = steam_dir()
        .map(|d| d.join("steam.exe"))
        .ok_or("Steam tidak ditemukan di PC ini. Buka Steam secara manual.")?;
    let failed = |e: io::Error| format!("Steam gagal dimulai ulang: {e}. Buka Steam secara manual.");
    if let Some(client) = Client::running() {
        Command::new(&exe).arg("-shutdown").spawn().map_err(failed)?;
        if !client.exited(Duration::from_secs(60)) {
            return Err("Steam belum mau ditutup. Tutup Steam lewat menu Steam > Exit, lalu buka lagi.".into());
        }
    }
    Command::new(&exe).spawn().map_err(failed)?;
    Ok(())
}

/// Token string berkutip dari format VDF/ACF milik Valve.
fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(e) => s.push(e),
                            None => break,
                        },
                        c => s.push(c),
                    }
                }
                out.push(s);
            }
            '{' | '}' => out.push(format!("\0{c}")),
            _ => {}
        }
    }
    out
}

/// Semua pasangan kunci/nilai beserta kedalamannya.
fn pairs(text: &str) -> Vec<(usize, String, String)> {
    let toks = tokens(text);
    let (mut out, mut depth, mut i) = (Vec::new(), 0usize, 0);
    while i < toks.len() {
        match toks[i].as_str() {
            "\0{" => depth += 1,
            "\0}" => depth = depth.saturating_sub(1),
            key => {
                if let Some(value) = toks.get(i + 1).filter(|t| !t.starts_with('\0')) {
                    out.push((depth, key.to_string(), value.clone()));
                    i += 1;
                }
            }
        }
        i += 1;
    }
    out
}

pub fn parse_libraries(vdf: &str) -> Vec<PathBuf> {
    pairs(vdf)
        .into_iter()
        .filter(|(depth, key, _)| *depth == 2 && key.eq_ignore_ascii_case("path"))
        .map(|(_, _, value)| PathBuf::from(value))
        .collect()
}

pub fn parse_manifest(acf: &str, library: &Path) -> Option<Game> {
    let pairs = pairs(acf);
    let get = |name: &str| {
        pairs
            .iter()
            .find(|(depth, key, _)| *depth == 1 && key.eq_ignore_ascii_case(name))
            .map(|(_, _, value)| value.clone())
    };
    Some(Game {
        appid: get("appid")?.parse().ok()?,
        name: get("name")?,
        install_dir: get("installdir").filter(|d| !d.is_empty())?,
        size: get("SizeOnDisk").and_then(|s| s.parse().ok()).unwrap_or(0),
        library: library.to_path_buf(),
        ready: get("StateFlags").as_deref() == Some("4"),
        owner: get("LastOwner").and_then(|s| s.parse().ok()),
    })
}

pub fn libraries() -> Vec<PathBuf> {
    let Some(steam) = steam_dir() else {
        return Vec::new();
    };
    let mut libs = fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf"))
        .map(|t| parse_libraries(&t))
        .unwrap_or_default();
    libs.retain(|l| l.join("steamapps").is_dir());
    if libs.is_empty() && steam.join("steamapps").is_dir() {
        libs.push(steam);
    }
    libs
}

pub fn games() -> Vec<Game> {
    let mut out = Vec::new();
    for lib in libraries() {
        let Ok(dir) = fs::read_dir(lib.join("steamapps")) else {
            continue;
        };
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                continue;
            }
            let game = fs::read_to_string(entry.path())
                .ok()
                .and_then(|t| parse_manifest(&t, &lib));
            // 228980 = Steamworks Common Redistributables, bukan game.
            if let Some(g) = game.filter(|g| g.appid != 228980 && g.path().is_dir()) {
                out.push(g);
            }
        }
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACF: &str = r#""AppState"
{
	"appid"		"620"
	"name"		"Portal \"2\""
	"StateFlags"		"4"
	"installdir"		"Portal 2"
	"SizeOnDisk"		"1234"
	"LastOwner"		"76561197960265729"
	"InstalledDepots" { "621" { "manifest" "9" "size" "7" } }
	"UserConfig" { "name" "salah" }
}"#;

    #[test]
    fn parses_manifest() {
        let g = parse_manifest(ACF, Path::new("D:\\Lib")).unwrap();
        assert_eq!((g.appid, g.name.as_str(), g.size, g.ready), (620, "Portal \"2\"", 1234, true));
        assert_eq!(g.path(), PathBuf::from("D:\\Lib\\steamapps\\common\\Portal 2"));
        assert_eq!(g.owner, Some(76561197960265729));
        let updating = ACF.replace("\"4\"", "\"1026\"");
        assert!(!parse_manifest(&updating, Path::new("D:\\")).unwrap().ready);
        assert!(parse_manifest("rusak {", Path::new("D:\\")).is_none());
    }

    #[test]
    fn account_number_becomes_steam_id() {
        assert_eq!(steam_id(1), Some(76561197960265729));
        assert_eq!(steam_id(0), None);
    }

    #[test]
    fn parses_libraries() {
        let vdf = r#""libraryfolders" { "0" { "path" "C:\\Steam" "apps" { "228980" "0" } } "1" { "path" "D:\\Games" } }"#;
        assert_eq!(parse_libraries(vdf), [PathBuf::from("C:\\Steam"), PathBuf::from("D:\\Games")]);
    }

    /// `cargo test live_account -- --ignored` di PC yang Steam-nya sedang login.
    #[test]
    #[ignore = "perlu Steam yang sedang login"]
    fn live_account_matches_installed_games() {
        let id = account().unwrap();
        assert!(games().iter().any(|g| g.owner == Some(id)));
        assert!(!game_running());
    }
}
