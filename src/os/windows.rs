//! Bagian yang bergantung pada Windows.

use std::fs::{self, File};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawSocket;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
use windows_sys::Win32::NetworkManagement::IpHelper::{ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToIndex};
use windows_sys::Win32::Networking::WinSock::{WSAPoll, POLLRDNORM, POLLWRNORM, WSAPOLLFD};
use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
use winreg::{enums::HKEY_CURRENT_USER, enums::HKEY_LOCAL_MACHINE, RegKey};

use crate::adapter::{is_cable_description, Adapter};
use crate::lang::{tr, trf};

// ------------------------------------------------------------------- Steam

const KEY: &str = r"Software\Valve\Steam";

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

pub fn account_id() -> Option<u64> {
    Client::running().and_then(|_| steam_id(registry_number(&format!(r"{KEY}\ActiveProcess"), "ActiveUser")))
}

/// Ada game Steam yang sedang dimainkan di PC ini.
pub fn game_running() -> bool {
    registry_number(KEY, "RunningAppID") != 0 && Client::running().is_some()
}

/// Tutup Steam dengan opsi resminya (`-shutdown`), lalu buka lagi.
pub fn restart_steam() -> Result<(), String> {
    let exe = steam_dir()
        .map(|d| d.join("steam.exe"))
        .ok_or(tr("Steam tidak ditemukan di PC ini. Buka Steam secara manual.", "Steam was not found on this PC. Open Steam manually."))?;
    let failed = |e: io::Error| trf!("Steam gagal dimulai ulang: {e}. Buka Steam secara manual.", "Steam could not be restarted: {e}. Open Steam manually.");
    if let Some(client) = Client::running() {
        Command::new(&exe).arg("-shutdown").spawn().map_err(failed)?;
        if !client.exited(Duration::from_secs(60)) {
            return Err(tr("Steam belum mau ditutup. Tutup Steam lewat menu Steam > Exit, lalu buka lagi.", "Steam has not closed yet. Close it from Steam > Exit, then open it again.").into());
        }
    }
    Command::new(&exe).spawn().map_err(failed)?;
    Ok(())
}

// ------------------------------------------------------------------- berkas

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.seek_read(buf, at)
}

pub fn write_at(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.seek_write(buf, at)
}

/// Windows tidak punya bit "bisa dijalankan".
pub fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

pub fn set_executable(_f: &File) -> io::Result<()> {
    Ok(())
}

/// Symlink dan junction di Windows dilewati: game Steam tidak memerlukannya.
pub fn link_target(_path: &Path) -> Option<String> {
    None
}

pub fn make_link(_target: &str, _at: &Path) -> io::Result<()> {
    Ok(())
}

pub fn free_space(path: &Path) -> Option<u64> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: `wide` diakhiri nol dan `free` hidup selama pemanggilan.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

// ------------------------------------------------------------------- sistem

/// Tunggu sampai socket bisa dibaca atau ditulis, paling lama `ms`.
pub fn poll(sock: &TcpStream, write: bool, ms: i32) -> io::Result<()> {
    let events = if write { POLLWRNORM } else { POLLRDNORM };
    let mut fd = WSAPOLLFD { fd: sock.as_raw_socket() as usize, events, revents: 0 };
    // SAFETY: `fd` menunjuk satu entri yang hidup selama pemanggilan.
    if unsafe { WSAPoll(&mut fd, 1, ms) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn random(buf: &mut [u8]) -> io::Result<()> {
    // SAFETY: panjang yang diberikan sesuai dengan buffer.
    let status = unsafe {
        BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status != 0 {
        return Err(io::Error::other(tr("Generator angka acak Windows gagal", "The Windows random number generator failed")));
    }
    Ok(())
}

/// Cegah Windows masuk mode sleep selama transfer berjalan.
pub struct KeepAwake;

impl KeepAwake {
    pub fn new() -> Self {
        // SAFETY: hanya mengubah status daya milik thread ini.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        KeepAwake
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: seperti di atas; mengembalikan keadaan normal.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Bahasa awal: Inggris, kecuali tampilan Windows berbahasa Indonesia.
pub fn system_is_english() -> bool {
    const INDONESIAN: u16 = 0x21;
    // SAFETY: fungsi tanpa argumen yang hanya membaca pengaturan pengguna.
    let language = unsafe { GetUserDefaultUILanguage() };
    language & 0x3ff != INDONESIAN
}

pub fn computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// Segoe UI biasa dan semibold.
pub fn font_files() -> Option<(String, String)> {
    let dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\";
    Some((dir.clone() + "segoeui.ttf", dir + "seguisb.ttf"))
}

// ---------------------------------------------------------------- notifikasi

/// Teks dikirim lewat variabel lingkungan, bukan disisipkan ke skrip, supaya
/// nama game tidak pernah dijalankan sebagai perintah.
const SCRIPT_TOAST: &str = r#"
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent(1)
$text = $xml.GetElementsByTagName('text')
$text.Item(0).AppendChild($xml.CreateTextNode($env:USBC_TITLE)) | Out-Null
$text.Item(1).AppendChild($xml.CreateTextNode($env:USBC_TEXT)) | Out-Null
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
"#;

/// Gagal menampilkan notifikasi tidak mengganggu apa pun, jadi diabaikan.
pub fn notify(title: &str, text: &str) {
    let (title, text) = (title.to_string(), text.to_string());
    thread::spawn(move || {
        let _ = powershell(SCRIPT_TOAST).env("USBC_TITLE", title).env("USBC_TEXT", text).output();
    });
}

// ------------------------------------------------------------------- jaringan

pub fn list_adapters() -> Vec<Adapter> {
    let Ok(raw) = ipconfig::get_adapters() else {
        return Vec::new();
    };
    let mut out: Vec<Adapter> = raw
        .iter()
        .filter(|a| a.if_type() != ipconfig::IfType::SoftwareLoopback)
        .map(|a| {
            let up = a.oper_status() == ipconfig::OperStatus::IfOperStatusUp;
            Adapter {
                id: a.adapter_name().to_string(),
                name: a.friendly_name().to_string(),
                description: a.description().to_string(),
                index: index_from_guid(a.adapter_name()).unwrap_or_else(|| a.ipv6_if_index()),
                up,
                is_cable: is_cable_description(a.description()),
                speed_bps: if up { a.transmit_link_speed() } else { 0 },
                ips: a.ip_addresses().to_vec(),
            }
        })
        .collect();
    // USB4 dan Thunderbolt didahulukan dari NCM, yang juga dipakai tethering ponsel.
    out.sort_by_key(|a| (!a.is_cable, !a.up, a.description.to_lowercase().contains("usbncm"), a.name.clone()));
    out
}

/// Nomor interface dari GUID adapter. `ipv6_if_index` tidak bisa diandalkan:
/// nilainya 0 kalau IPv6 dimatikan di adapter itu.
fn index_from_guid(name: &str) -> Option<u32> {
    let hex = name.trim_matches(['{', '}']).replace('-', "");
    if hex.len() != 32 {
        return None;
    }
    let guid = GUID::from_u128(u128::from_str_radix(&hex, 16).ok()?);
    // SAFETY: semua pointer menunjuk ke variabel lokal yang hidup selama pemanggilan.
    unsafe {
        let mut luid = std::mem::zeroed();
        let mut index = 0;
        let ok = ConvertInterfaceGuidToLuid(&guid, &mut luid) == 0
            && ConvertInterfaceLuidToIndex(&luid, &mut index) == 0;
        (ok && index != 0).then_some(index)
    }
}

/// Apakah PC ini punya controller USB4 yang dikelola Windows?
pub fn has_usb4_controller() -> bool {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Services\Usb4HostRouter\Enum")
        .and_then(|k| k.get_value::<u32, _>("Count"))
        .map(|n| n > 0)
        .unwrap_or(false)
}

pub fn discovery_bind(adapter: SocketAddr, group: SocketAddr) -> SocketAddr {
    let mut bind = adapter;
    bind.set_port(group.port());
    bind
}

// ------------------------------------------------------------------- firewall

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SCRIPT_FIREWALL: &str = include_str!("setup.ps1");

fn powershell(script: &str) -> Command {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = Command::new(exe);
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn error_text(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if text.is_empty() {
        trf!("PowerShell keluar dengan kode {:?}", "PowerShell exited with code {:?}", out.status.code())
    } else {
        text
    }
}

/// Dipanggil dari UI. Menampilkan UAC dan menunggu hasilnya (blocking).
pub fn repair() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log = std::env::temp_dir().join(format!("steam-usbc-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);

    let script = "$ErrorActionPreference='Stop'; \
        $a = '--elevated \"' + $env:USBC_LOG + '\"'; \
        $p = Start-Process -FilePath $env:USBC_EXE -ArgumentList $a -Verb RunAs -WindowStyle Hidden -Wait -PassThru; \
        exit $p.ExitCode";
    let out = powershell(script)
        .env("USBC_EXE", &exe)
        .env("USBC_LOG", &log)
        .output()
        .map_err(|e| e.to_string())?;

    let detail = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    if out.status.success() {
        Ok(())
    } else if !detail.trim().is_empty() {
        Err(detail.trim().to_string())
    } else {
        Err(trf!("Dibatalkan atau gagal meminta izin admin. {}", "Cancelled, or admin permission could not be requested. {}", error_text(&out)))
    }
}

/// Titik masuk proses yang sudah ber-hak admin: `--elevated <log>`.
pub fn elevated_main(args: &[String]) -> i32 {
    let [log] = args else { return 2 };
    match apply() {
        Ok(()) => 0,
        Err(e) => {
            let _ = std::fs::write(log, e);
            1
        }
    }
}

fn apply() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = powershell(SCRIPT_FIREWALL).env("USBC_EXE", exe).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(error_text(&out))
    }
}

/// Versi 0.1 memasang IP tetap 10.77.77.x dan memblokir port LAN Steam di Wi-Fi.
pub fn has_legacy_settings(adapters: &[Adapter]) -> bool {
    let fixed_ip = adapters
        .iter()
        .flat_map(|a| &a.ips)
        .any(|ip| matches!(ip, IpAddr::V4(v4) if v4.octets()[..3] == [10, 77, 77]));
    fixed_ip || steam_ports_blocked()
}

fn steam_ports_blocked() -> bool {
    let key = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";
    RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(key).is_ok_and(|rules| {
        rules.enum_values().flatten().any(|(_, value)| {
            let rule = value.to_string();
            rule.contains("EmbedCtxt=Steam USB-C|") && rule.contains("Action=Block")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_does_not_depend_on_ipv6() {
        for a in ipconfig::get_adapters().unwrap() {
            if a.if_type() == ipconfig::IfType::SoftwareLoopback {
                continue;
            }
            let index = index_from_guid(a.adapter_name()).unwrap_or_else(|| panic!("{}", a.friendly_name()));
            if a.ipv6_if_index() != 0 {
                assert_eq!(index, a.ipv6_if_index(), "{}", a.friendly_name());
            }
        }
        assert_eq!(index_from_guid("bukan guid"), None);
    }
}
