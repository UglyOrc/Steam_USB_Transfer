# Steam USB-C

Aplikasi Windows (Rust) untuk menyalin game Steam dari satu PC ke PC lain lewat kabel USB-C ke USB-C, tanpa mengunduh ulang dari internet.

## Dibuat dengan bantuan AI

Aplikasi ini dibuat oleh AI dengan kesadaran penuh penciptanya. AI dipakai sebagai alat, tidak diberi kekuasaan sepenuhnya: arah dan keputusan tetap di tangan pencipta.

## Unduh

Unduh [`steam-usbc.exe`](dist/release/steam-usbc.exe) (klik **Download raw file**), lalu salin ke kedua PC. Tidak perlu dipasang.

Untuk memastikan file-nya utuh, jalankan `Get-FileHash steam-usbc.exe` di PowerShell. Hasil untuk versi 0.4.0:

```
047D4E90D9961908A955597272A7CA2A53D2255B2054F53205807057B645DD50
```

## Syarat

- Windows 11 di kedua PC.
- Port **USB4 atau Thunderbolt** di kedua PC. Port USB-C biasa (USB 3.x) tidak bisa membuat jaringan antar PC.
- Kabel **USB4 atau Thunderbolt**. Kabel charger biasanya hanya USB 2.0 dan tidak bisa dipakai.
- Steam terbuka dan sudah login di kedua PC, dengan **akun Steam yang sama**, dan akun itu memiliki game-nya.
- Versi aplikasi yang sama di kedua PC. Versi 0.4 memakai protokol baru, jadi tidak terhubung ke versi sebelumnya.

## Cara pakai

1. Buka `steam-usbc.exe` di kedua PC dan sambungkan kabel. Kalau Windows menampilkan dialog firewall, pilih **Allow** dan centang **Public networks**.
2. Di PC yang punya game, klik **Kirim**.
3. Di PC penerima, pilih library Steam, lalu klik **Terima**.
4. Setelah selesai, Steam di PC penerima dimulai ulang sendiri dan game muncul sebagai terpasang. Kalau Anda sedang bermain di PC itu, Steam baru dimulai ulang setelah game ditutup. Ini bisa dimatikan di **Pengaturan**.

Disarankan menjalankan *Properties > Installed Files > Verify integrity of game files* sebelum bermain.

## Perlu diketahui

- Game harus terpasang penuh di PC pengirim, dan belum ada di PC penerima. Kalau di penerima sedang diunduh atau sudah terpasang, uninstall dulu di sana.
- Kalau kabel terlepas, pasang lagi dalam 2 menit dan transfer berlanjut sendiri. Lewat dari itu, kirim game yang sama lagi untuk melanjutkan dari blok terakhir. Datanya disimpan di `steamapps\common\.steam-usbc-<appid>`. Kalau tidak jadi, klik **Hapus file sementara** atau hapus folder itu.
- Isi Workshop dan save game di luar folder game tidak ikut disalin.
- PC tidak akan sleep otomatis selama transfer.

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
