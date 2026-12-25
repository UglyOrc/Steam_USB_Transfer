//! Membaca instalasi Steam lokal: library, daftar game, dan manifest.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::lang::tr;
pub use crate::os::{game_running, restart_steam as restart, steam_dir};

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
    /// Nomor versi game menurut Steam.
    pub build: u64,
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

/// Akun yang sedang login di PC ini, menurut catatan yang ditulis Steam sendiri.
/// Hanya dibaca: proses Steam tidak disentuh, sesuai Steam Subscriber Agreement
/// bagian 4 yang melarang software lain mencampuri jalannya Steam.
pub fn account() -> io::Result<u64> {
    crate::os::account_id().ok_or_else(|| {
        io::Error::other(tr(
            "Steam belum terbuka atau belum login di PC ini. Buka Steam, login, lalu coba lagi.",
            "Steam is not open or not signed in on this PC. Open Steam, sign in, then try again.",
        ))
    })
}

/// Akun bertanda `MostRecent` di `loginusers.vdf`.
#[cfg_attr(windows, allow(dead_code))]
pub fn most_recent_user(vdf: &str) -> Option<u64> {
    let (mut current, mut users) = (None, Vec::new());
    let mut tokens = tokens(vdf).into_iter().peekable();
    while let Some(token) = tokens.next() {
        if tokens.peek().is_some_and(|t| t == "\0{") {
            current = token.parse::<u64>().ok();
            users.extend(current);
        } else if token.eq_ignore_ascii_case("MostRecent") && tokens.peek().is_some_and(|t| t == "1") {
            return current;
        }
    }
    // Tanpa tanda itu, hanya aman kalau akunnya cuma satu.
    (users.len() == 1).then(|| users[0])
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
        build: get("buildid").and_then(|s| s.parse().ok()).unwrap_or(0),
    })
}

/// Folder isi Workshop satu game.
pub fn workshop_dir(library: &Path, appid: u32) -> PathBuf {
    library.join("steamapps").join("workshop").join("content").join(appid.to_string())
}

pub fn workshop_manifest_path(library: &Path, appid: u32) -> PathBuf {
    library.join("steamapps").join("workshop").join(format!("appworkshop_{appid}.acf"))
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
        assert_eq!(g.path(), Path::new("D:\\Lib").join("steamapps").join("common").join("Portal 2"));
        assert_eq!(g.owner, Some(76561197960265729));
        let updating = ACF.replace("\"4\"", "\"1026\"");
        assert!(!parse_manifest(&updating, Path::new("D:\\")).unwrap().ready);
        assert!(parse_manifest("rusak {", Path::new("D:\\")).is_none());
    }

    #[test]
    fn finds_the_most_recent_user() {
        let vdf = r#""users" { "76561197960265729" { "MostRecent" "0" } "76561197960265730" { "mostrecent" "1" } }"#;
        assert_eq!(most_recent_user(vdf), Some(76561197960265730));
        assert_eq!(most_recent_user(r#""users" {}"#), None);
        assert_eq!(most_recent_user(r#""users" { "7" { "AccountName" "a" } }"#), Some(7));
        assert_eq!(most_recent_user(r#""users" { "7" {} "8" {} }"#), None);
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
