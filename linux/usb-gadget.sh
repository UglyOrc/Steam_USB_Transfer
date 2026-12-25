#!/usr/bin/env bash
# Jadikan port USB-C Steam Deck sebagai kartu jaringan (USB NCM), supaya PC
# Windows yang disambung dengan kabel USB-C melihatnya sebagai jaringan.
# Syarat: BIOS > Advanced > USB Configuration > USB Dual-Role Device = DRD.
#
#   sudo ./usb-gadget.sh start
#   sudo ./usb-gadget.sh stop
set -euo pipefail

gadget=/sys/kernel/config/usb_gadget/steamusbc

die() {
    echo "$1" >&2
    exit 1
}

stop() {
    [ -d "$gadget" ] || return 0
    echo "" > "$gadget/UDC" 2>/dev/null || true
    rm -f "$gadget/os_desc/c.1" "$gadget/configs/c.1/ncm.usb0"
    rmdir "$gadget/configs/c.1/strings/0x409" "$gadget/configs/c.1" \
        "$gadget/functions/ncm.usb0" "$gadget/strings/0x409" "$gadget"
}

start() {
    modprobe libcomposite
    modprobe usb_f_ncm
    udc=$(ls /sys/class/udc 2>/dev/null | head -n 1)
    [ -n "$udc" ] || die "Port USB belum bisa jadi perangkat. Aktifkan DRD di BIOS, lalu nyalakan ulang."
    stop

    mkdir -p "$gadget/strings/0x409" "$gadget/configs/c.1/strings/0x409" "$gadget/functions/ncm.usb0"
    # ID gadget komposit milik Linux Foundation.
    echo 0x1d6b > "$gadget/idVendor"
    echo 0x0104 > "$gadget/idProduct"
    echo "Steam USB-C" > "$gadget/strings/0x409/product"
    echo "Steam USB-C" > "$gadget/strings/0x409/manufacturer"
    cat /etc/machine-id > "$gadget/strings/0x409/serialnumber"
    echo "NCM" > "$gadget/configs/c.1/strings/0x409/configuration"

    # Penanda WINNCM membuat Windows memakai driver NCM bawaannya.
    echo 1 > "$gadget/os_desc/use"
    echo 0xcd > "$gadget/os_desc/b_vendor_code"
    echo MSFT100 > "$gadget/os_desc/qw_sign"
    echo WINNCM > "$gadget/functions/ncm.usb0/os_desc/interface.ncm/compatible_id"

    ln -s "$gadget/functions/ncm.usb0" "$gadget/configs/c.1/"
    ln -s "$gadget/configs/c.1" "$gadget/os_desc"
    echo "$udc" > "$gadget/UDC"

    interface=$(cat "$gadget/functions/ncm.usb0/ifname")
    # Tanpa ini NetworkManager menunggu DHCP lalu mematikan sambungannya.
    command -v nmcli >/dev/null && nmcli device set "$interface" managed no || true
    ip link set "$interface" up
    echo "Siap. Sambungkan kabel ke PC, lalu buka aplikasi. Antarmuka: $interface"
}

[ "$(id -u)" -eq 0 ] || die "Jalankan dengan sudo."
case "${1:-}" in
    start) start ;;
    stop) stop && echo "Mode USB dimatikan." ;;
    *) die "Pemakaian: sudo ./usb-gadget.sh start|stop" ;;
esac
