//! Perbaikan koneksi yang butuh hak admin: membersihkan pengaturan versi lama
//! dan mengizinkan aplikasi di firewall. Aplikasi menjalankan dirinya sendiri
//! lewat UAC dengan argumen `--elevated`, lalu proses itu menjalankan
//! `setup.ps1` yang tertanam.

use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output};

use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};

use crate::adapter::Adapter;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SCRIPT: &str = include_str!("setup.ps1");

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
        format!("PowerShell keluar dengan kode {:?}", out.status.code())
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
        Err(format!("Dibatalkan atau gagal meminta izin admin. {}", error_text(&out)))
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
    let out = powershell(SCRIPT).env("USBC_EXE", exe).output().map_err(|e| e.to_string())?;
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
