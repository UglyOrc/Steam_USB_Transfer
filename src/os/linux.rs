//! Bagian yang bergantung pada Linux, terutama SteamOS di Steam Deck.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use crate::adapter::Adapter;
use crate::lang::{tr, trf};
use crate::steam;

// ------------------------------------------------------------------- Steam

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn steam_dir() -> Option<PathBuf> {
    let home = home()?;
    [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"]
        .into_iter()
        .map(|p| home.join(p))
        .find(|p| p.join("steamapps").is_dir())
}

/// Argumen setiap proses yang sedang berjalan.
fn processes() -> impl Iterator<Item = (PathBuf, Vec<u8>)> {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let cmdline = fs::read(e.path().join("cmdline")).ok()?;
        Some((e.path(), cmdline))
    })
}

fn steam_running() -> bool {
    processes().any(|(dir, _)| fs::read_to_string(dir.join("comm")).is_ok_and(|c| c.trim() == "steam"))
}

/// Akun yang login. Linux tidak punya catatan "akun aktif" seperti registry
/// Windows, jadi dipakai akun terakhir selama Steam berjalan.
pub fn account_id() -> Option<u64> {
    if !steam_running() {
        return None;
    }
    let users = fs::read_to_string(steam_dir()?.join("config/loginusers.vdf")).ok()?;
    steam::most_recent_user(&users)
}

/// Steam membungkus setiap game dengan `reaper SteamLaunch AppId=...`.
pub fn game_running() -> bool {
    processes().any(|(_, cmdline)| cmdline.split(|b| *b == 0).any(|a| a == b"SteamLaunch"))
}

pub fn restart_steam() -> Result<(), String> {
    let failed = |e: io::Error| {
        trf!("Steam gagal dimulai ulang: {e}. Buka Steam secara manual.", "Steam could not be restarted: {e}. Open Steam manually.")
    };
    let was_running = steam_running();
    if was_running {
        Command::new("steam").arg("-shutdown").spawn().map_err(failed)?;
        let end = Instant::now() + Duration::from_secs(60);
        while steam_running() {
            if Instant::now() > end {
                return Err(tr(
                    "Steam belum mau ditutup. Tutup Steam lewat menu Steam > Exit, lalu buka lagi.",
                    "Steam has not closed yet. Close it from Steam > Exit, then open it again.",
                )
                .into());
            }
            thread::sleep(Duration::from_millis(500));
        }
    }
    // Di Gaming Mode, sesi membuka Steam lagi sendiri.
    let gaming_mode = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d == "gamescope");
    if !(gaming_mode && was_running) {
        Command::new("steam").spawn().map_err(failed)?;
    }
    Ok(())
}

// ------------------------------------------------------------------- berkas

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(buf, at)
}

pub fn write_at(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.write_at(buf, at)
}

pub fn is_executable(meta: &fs::Metadata) -> bool {
    meta.permissions().mode() & 0o111 != 0
}

pub fn set_executable(f: &File) -> io::Result<()> {
    let mut permissions = f.metadata()?.permissions();
    permissions.set_mode(permissions.mode() | 0o755);
    f.set_permissions(permissions)
}

pub fn link_target(path: &Path) -> Option<String> {
    fs::read_link(path).ok()?.into_os_string().into_string().ok()
}

pub fn make_link(target: &str, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

pub fn free_space(path: &Path) -> Option<u64> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` diakhiri nol, dan `stat` diisi penuh kalau hasilnya 0.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut stat) == 0).then(|| stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

// ------------------------------------------------------------------- sistem

/// Tunggu sampai socket bisa dibaca atau ditulis, paling lama `ms`.
pub fn poll(sock: &TcpStream, write: bool, ms: i32) -> io::Result<()> {
    let events = if write { libc::POLLOUT } else { libc::POLLIN };
    let mut fd = libc::pollfd { fd: sock.as_raw_fd(), events, revents: 0 };
    // SAFETY: `fd` menunjuk satu entri yang hidup selama pemanggilan.
    if unsafe { libc::poll(&mut fd, 1, ms) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(())
}

pub fn random(buf: &mut [u8]) -> io::Result<()> {
    File::open("/dev/urandom")?.read_exact(buf)
}

/// Cegah sleep selama transfer. Kalau `systemd-inhibit` tidak ada, diabaikan.
pub struct KeepAwake(Option<Child>);

impl KeepAwake {
    pub fn new() -> Self {
        let child = Command::new("systemd-inhibit")
            .args(["--what=sleep:idle", "--who=Steam USB-C", "--why=Transfer game", "sleep", "infinity"])
            .spawn();
        KeepAwake(child.ok())
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn system_is_english() -> bool {
    let language = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()));
    !language.is_some_and(|l| l.starts_with("id"))
}

pub fn computer_name() -> Option<String> {
    let name = fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    Some(name.trim().to_string())
}

pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| Some(home()?.join(".config")))
}

/// Huruf bawaan egui sudah cukup di Linux.
pub fn font_files() -> Option<(String, String)> {
    None
}

pub fn notify(title: &str, text: &str) {
    if let Ok(mut child) = Command::new("notify-send").args(["--", title, text]).spawn() {
        thread::spawn(move || child.wait());
    }
}

// ------------------------------------------------------------------- jaringan

pub fn has_usb4_controller() -> bool {
    fs::read_dir("/sys/bus/thunderbolt/devices").is_ok_and(|mut d| d.next().is_some())
}

/// Kabel langsung: Thunderbolt, atau mode USB gadget di Steam Deck.
fn is_cable(name: &str) -> bool {
    let device = Path::new("/sys/class/net").join(name);
    // Kernel menandai antarmuka mode gadget dengan DEVTYPE=gadget.
    if fs::read_to_string(device.join("uevent")).is_ok_and(|u| u.lines().any(|l| l == "DEVTYPE=gadget")) {
        return true;
    }
    let driver = fs::read_link(device.join("device/driver")).unwrap_or_default();
    let path = fs::canonicalize(&device).unwrap_or_default();
    // `cdc_ncm` adalah sisi host dari Deck yang berada dalam mode gadget.
    driver.ends_with("thunderbolt-net") || driver.ends_with("cdc_ncm") || path.to_string_lossy().contains("gadget")
}

pub fn list_adapters() -> Vec<Adapter> {
    let mut found: HashMap<String, Adapter> = HashMap::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: daftar dari getifaddrs dibaca selagi hidup dan dibebaskan sekali.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return Vec::new();
        }
        let mut next = list;
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            if entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0 {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
            let adapter = found.entry(name.clone()).or_insert_with(|| {
                let up = entry.ifa_flags & libc::IFF_RUNNING as u32 != 0;
                let speed = fs::read_to_string(format!("/sys/class/net/{name}/speed"));
                let mbps = speed.ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
                Adapter {
                    id: name.clone(),
                    name: name.clone(),
                    description: name.clone(),
                    index: libc::if_nametoindex(entry.ifa_name),
                    up,
                    is_cable: is_cable(&name),
                    speed_bps: if up { mbps * 1_000_000 } else { 0 },
                    ips: Vec::new(),
                }
            });
            let Some(address) = entry.ifa_addr.as_ref() else { continue };
            match address.sa_family as i32 {
                libc::AF_INET => {
                    let a = &*(entry.ifa_addr as *const libc::sockaddr_in);
                    adapter.ips.push(IpAddr::V4(Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes())));
                }
                libc::AF_INET6 => {
                    let a = &*(entry.ifa_addr as *const libc::sockaddr_in6);
                    adapter.ips.push(IpAddr::V6(Ipv6Addr::from(a.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    let mut out: Vec<Adapter> = found.into_values().collect();
    out.sort_by_key(|a| (!a.is_cable, !a.up, a.name.clone()));
    out
}

/// Linux hanya menerima multicast kalau socket diikat ke alamat grupnya.
pub fn discovery_bind(_adapter: SocketAddr, group: SocketAddr) -> SocketAddr {
    group
}

// ------------------------------------------------------------------- firewall

pub fn repair() -> Result<(), String> {
    Err(tr("Izinkan port aplikasi di firewall Linux Anda.", "Allow the app in your Linux firewall.").into())
}

pub fn elevated_main(_args: &[String]) -> i32 {
    2
}

/// Pengaturan versi lama hanya pernah dipasang di Windows.
pub fn has_legacy_settings(_adapters: &[Adapter]) -> bool {
    false
}
