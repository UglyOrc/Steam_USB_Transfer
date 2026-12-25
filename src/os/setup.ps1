# Ditanam ke dalam steam-usbc.exe dan dijalankan dengan hak admin (UAC).
# Masukan: USBC_EXE
$ErrorActionPreference = 'Stop'
$group = 'Steam USB-C'
$prefix = '10.77.77.'

# Bersihkan pengaturan versi lama: aturan firewall (termasuk blokir Wi-Fi) dan IP tetap.
Get-NetFirewallRule -Group $group -ErrorAction SilentlyContinue | Remove-NetFirewallRule
Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
    Where-Object { $_.IPAddress.StartsWith($prefix) } |
    ForEach-Object {
        $index = $_.InterfaceIndex
        Remove-NetIPAddress -InterfaceIndex $index -IPAddress $_.IPAddress -Confirm:$false
        Set-NetIPInterface -InterfaceIndex $index -AddressFamily IPv4 -Dhcp Enabled -AutomaticMetric Enabled
    }

# Menutup dialog firewall Windows membuat aturan blokir untuk aplikasi ini.
# Aturan blokir selalu menang atas aturan izin, jadi harus dihapus.
Get-NetFirewallApplicationFilter -Program $env:USBC_EXE -ErrorAction SilentlyContinue |
    Get-NetFirewallRule |
    Where-Object { $_.Action -eq 'Block' } |
    Remove-NetFirewallRule

New-NetFirewallRule -Group $group -DisplayName 'Steam USB-C: aplikasi' -Direction Inbound -Action Allow `
    -Program $env:USBC_EXE -RemoteAddress LocalSubnet | Out-Null
exit 0
