# Steam USB-C

Aplikasi Windows (Rust) untuk menyalin game Steam dari satu PC ke PC lain lewat kabel USB-C ke USB-C, tanpa mengunduh ulang dari internet. Antarmukanya tersedia dalam bahasa Indonesia dan Inggris.

## Dibuat dengan bantuan AI

Aplikasi ini dibuat oleh AI dengan kesadaran penuh penciptanya. AI dipakai sebagai alat, tidak diberi kekuasaan sepenuhnya: arah dan keputusan tetap di tangan pencipta.

## Status pengujian

- **Windows ke Windows:** jalur utama aplikasi. Lulus tes otomatis di satu PC (dua salinan aplikasi). Versi 0.5.0 **belum diuji antar dua PC dengan kabel**.
- **Linux (Steam Deck) dengan Windows, ke dua arah: masih eksperimental** dan perlu uji coba nyata. Versi Linux lulus tes otomatis di Ubuntu lewat GitHub Actions (dua salinan aplikasi di satu mesin), tetapi aplikasinya belum pernah dibuka di Linux atau Steam Deck.

## Unduh

Unduh [`steam-usbc.exe`](dist/release/steam-usbc.exe) (klik **Download raw file**), lalu salin ke kedua PC. Tidak perlu dipasang.

Untuk memastikan file-nya utuh, jalankan `Get-FileHash steam-usbc.exe` di PowerShell. Hasil untuk versi 0.5.0:

```
D616C9D6220EB74914DE72C70D91051F9D58261C441F0929DF78767DC584E953
```

## Syarat

- Windows 11 di kedua PC (untuk Steam Deck dan Linux, lihat bagiannya di bawah).
- Port **USB4 atau Thunderbolt** di kedua PC. Port USB-C biasa (USB 3.x) tidak bisa membuat jaringan antar PC.
- Kabel **USB4 atau Thunderbolt**. Kabel charger biasanya hanya USB 2.0 dan tidak bisa dipakai.
- Steam terbuka dan sudah login di kedua PC, dengan **akun Steam yang sama**, dan akun itu memiliki game-nya.
- Versi aplikasi yang sama di kedua PC. Versi 0.5 memakai protokol baru, jadi tidak terhubung ke versi sebelumnya.

## Cara pakai

1. Buka `steam-usbc.exe` di kedua PC dan sambungkan kabel. Kalau Windows menampilkan dialog firewall, pilih **Allow** dan centang **Public networks**.
2. Di PC yang punya game, klik **Kirim**.
3. Di PC penerima, pilih library Steam, lalu klik **Terima**.
4. Setelah selesai, Steam di PC penerima dimulai ulang sendiri dan game muncul sebagai terpasang. Kalau Anda sedang bermain di PC itu, Steam baru dimulai ulang setelah game ditutup. Ini bisa dimatikan di **Pengaturan**.

## Fitur

- **Perbarui game yang sudah terpasang.** Tombolnya berubah menjadi **Perbarui**, dan hanya blok yang berbeda yang dikirim. File tambahan di folder game (mod, pengaturan) tetap ada.
- **Kirim beberapa game sekaligus.** Centang game, lalu klik **Kirim N game**. Penerima cukup menerima sekali, dan Steam dimulai ulang sekali di akhir.
- **Isi Workshop ikut disalin.**
- **Info sebelum mengirim:** ukuran game, ruang kosong di PC lain, game yang sudah ada di sana, dan perkiraan waktu setelah **Tes kabel**.
- **Tes kabel** mengukur kecepatan sambungan dalam beberapa detik.
- **Urutkan daftar** menurut nama atau ukuran.
- **Notifikasi Windows** saat transfer selesai atau gagal, kalau jendela aplikasi sedang tidak dilihat.
- **Bahasa** Indonesia atau Inggris, diganti di **Pengaturan**.

Disarankan menjalankan *Properties > Installed Files > Verify integrity of game files* sebelum bermain.

## Perlu diketahui

- Game harus terpasang penuh di PC pengirim. Di PC penerima, game itu harus belum ada, atau terpasang penuh oleh akun yang sama (lalu diperbarui). Kalau sedang diunduh di sana, selesaikan atau uninstall dulu.
- Saat memperbarui, disk penerima perlu ruang kosong sebesar ukuran game, karena versi baru disusun dulu di sebelah versi lama. File lama yang sudah tidak dipakai game tidak dihapus.
- Kalau kabel terlepas, pasang lagi dalam 2 menit dan transfer berlanjut sendiri. Lewat dari itu, kirim game yang sama lagi untuk melanjutkan dari blok terakhir. Datanya disimpan di `steamapps\common\.steam-usbc-<appid>`. Kalau tidak jadi, klik **Hapus file sementara** atau hapus folder itu.
- Save game di luar folder game tidak ikut disalin.
- PC tidak akan sleep otomatis selama transfer.

## Steam Deck dan Linux (eksperimen)

Versi Linux **belum diuji di perangkat asli**. Steam Deck tidak punya USB4, jadi port USB-C-nya diubah menjadi kartu jaringan (mode USB gadget). PC Windows cukup memakai port USB biasa.

1. Di Deck, masuk BIOS (matikan, tahan **Volume Naik** sambil menekan **Power**), buka *Setup Utility > Advanced > USB Configuration*, ubah **USB Dual-Role Device** menjadi **DRD**. Kalau Deck Anda juga memakai Windows, jangan lakukan ini: ada laporan port USB berhenti berfungsi di Windows.
2. Masuk Desktop Mode, ekstrak `steam-usbc-linux.tar.gz`, lalu jalankan `sudo ./usb-gadget.sh start`. Kalau belum pernah membuat sandi, jalankan `passwd` dulu.
3. Sambungkan kabel USB-C dari Deck ke PC, lalu buka `./steam-usbc` di Deck dan `steam-usbc.exe` di PC.
4. Selesai memakai, jalankan `sudo ./usb-gadget.sh stop`. Mode ini juga hilang setelah Deck dinyalakan ulang.

Untuk game versi Windows yang disalin ke Deck, buka *Properties > Compatibility* di Steam dan paksa memakai Proton. Steam mungkin memeriksa ulang atau mengunduh sebagian file.

Di Linux, akun diperiksa dari akun terakhir di `loginusers.vdf` selama Steam berjalan, karena Steam di Linux tidak mencatat akun aktif seperti di Windows.

Kombinasi yang dituju:

| Pengirim ke penerima | Sambungan | Yang perlu diketahui |
|---|---|---|
| Windows ke Windows | Kabel USB4 atau Thunderbolt | |
| Windows ke Steam Deck | Kabel USB-C, Deck dalam mode gadget | Paksa memakai Proton di Deck |
| Steam Deck ke Windows | Kabel USB-C, Deck dalam mode gadget | Hanya game versi Windows (Proton) yang bisa dimainkan |
| Linux ke Linux | Thunderbolt, atau Deck dalam mode gadget ke PC Linux | Symlink dan izin eksekusi ikut disalin |

Untuk dua Steam Deck, jalankan `usb-gadget.sh` di salah satu saja; Deck yang lain menjadi host. Kalau sambungan tidak dikenali otomatis, pilih adapternya di **Pengaturan**.

File Linux dibuat oleh GitHub Actions: buka tab **Actions**, pilih build terbaru, lalu unduh **steam-usbc-linux**. macOS belum didukung.

## Kalau PC lain tidak terlihat

Setelah beberapa detik muncul tombol **Izinkan di firewall**. Tombol ini meminta izin admin, lalu menghapus pengaturan versi 0.1 (IP tetap 10.77.77.x dan blokir port Steam di Wi-Fi) dan mengizinkan aplikasi di firewall untuk jaringan lokal.

Untuk menghapus aturan firewall-nya, jalankan di Terminal (Admin): `Remove-NetFirewallRule -Group 'Steam USB-C'`

## Hanya untuk akun Steam yang sama

Aplikasi ini untuk memindahkan game antar perangkat milik satu orang. Sebelum isi game dikirim, kedua PC memeriksa sendiri:

1. Steam sedang berjalan dan sudah login.
2. Akun di kedua PC sama.
3. Game dipasang oleh akun itu (`LastOwner` di manifest). Game pinjaman dari Steam Families yang tercatat atas akun lain ditolak.

Pemeriksaan diulang setelah Anda mengklik Terima. Tidak ada pengaturan untuk mematikannya.

Batasnya: datanya dibaca dari catatan Steam di PC, yang bisa diubah oleh orang yang berniat curang. Steam sendiri tetap memeriksa kepemilikan saat game dijalankan lewat Steam.

## Aturan Steam

Dirancang mengikuti [Steam Subscriber Agreement](https://store.steampowered.com/subscriber_agreement/) (revisi 10 September 2026), tetapi tidak dibuat atau disetujui oleh Valve.

- Hanya untuk pemakaian pribadi dan nonkomersial dengan akun sendiri (bagian 2).
- Tidak memuat, mengubah, atau mengendalikan proses Steam dan game, dan tidak meniru protokol jaringan Steam (bagian 2 dan 4). Aplikasi hanya membaca registry dan manifest, lalu menyalin file.
- DRM dan pemeriksaan kepemilikan Steam tidak disentuh.
- Satu-satunya perintah ke Steam adalah opsi `-shutdown`, lalu membuka Steam lagi. Matikan **Mulai ulang Steam otomatis** kalau Anda ingin melakukannya sendiri.

## Cara kerja transfer

- 16 koneksi TCP. Jumlah yang aktif disesuaikan setiap detik menurut kecepatan yang terukur, dengan ide dari [Falcon](https://par.nsf.gov/servlets/purl/10419638).
- File dipecah menjadi blok 8 MB. File besar dan kecil dikirim bersamaan, supaya kabel tidak menganggur saat antivirus memeriksa file kecil.
- Setiap blok diverifikasi dengan BLAKE3. Blok yang rusak dikirim ulang.
- Blok yang selesai dicatat di jurnal. Setelah aplikasi dibuka ulang, data lama dihitung ulang hash-nya sebelum dilanjutkan.

Ukur kecepatan di satu PC: `cargo test --release bench -- --ignored --nocapture`

## Keamanan

Aplikasi hanya mendengarkan di adapter USB-C, dan setiap kiriman harus disetujui. Data tidak dienkripsi, jadi hati-hati jika memilih adapter lain secara manual di Pengaturan.

## Build

Pasang Rust dari <https://rustup.rs> (dengan Visual Studio Build Tools), lalu:

```
cargo test
cargo build --release
```

Hasilnya ada di `target\release\steam-usbc.exe`.

Sebelum membagikan exe hasil build sendiri, samarkan path pribadi. Tanpa ini, nama pengguna Windows ikut tertanam di dalam file. Di PowerShell:

```
$env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~"
cargo build --release
```
