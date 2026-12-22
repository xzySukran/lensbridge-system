# LensBridge system – v2.0.0

| | |
|---|---|
| **Komponen** | `lensbridge-system` (software PC, driver kamera virtual, installer, server signaling) |
| **Versi** | **2.0.0** (sebelumnya 1.0.0) |
| **Tanggal** | 22 Desember 2026 |
| **Tag rilis** | `desktop-v2.0.0` |
| **File unduhan** | `setupinstaller.exe` di GitHub Release; disajikan ke pengguna sebagai `LensBridge-Setup.exe` oleh download-web v1.2.0 |
| **Pasangan versi** | iphone-web **v1.5.0**, download-web **v1.2.0** |
| **Protokol** | tetap versi 1 (kompatibel dengan iphone-web 1.0.0 dan 1.5.0) |

> Versi 1.0.1 (perbaikan jaringan) tidak pernah dirilis terpisah; seluruh isinya masuk ke 2.0.0.

---

## 1. Ringkasan

Versi 2.0.0 membuat LensBridge bisa dipakai pengguna awam tanpa mengubah pengaturan Windows, menambah efek "Percantik" dan pengaturan orientasi di Control Panel, menurunkan delay video, serta mengganti installer lama (kotak dialog) dengan installer dan uninstaller modern berikon.

## 2. Perbaikan bug

### 2.1 "Server offline" di Wi-Fi tertentu (kos, kantor, sebagian ISP)

| | |
|---|---|
| **Gejala** | Control Panel menampilkan *Server offline* dan *Menunggu server…*; kode & PIN tidak pernah muncul, padahal server bisa dibuka di Chrome. |
| **Penyebab** | (1) DNS jaringan tidak menjawab / memblokir `*.workers.dev`; Chrome lolos karena memakai DNS aman sendiri. (2) IPv6 jaringan rusak: Windows mendahulukan alamat IPv6, aplikasi menunggu sampai habis waktu dan tidak pernah mencoba IPv4. |
| **Perbaikan** | Modul baru `desktop/app/src/net.rs`: <br>• **Happy Eyeballs** – IPv6 dan IPv4 dicoba bergantian dengan jeda 250 ms, koneksi pertama yang berhasil dipakai. <br>• **DNS-over-HTTPS** – bila DNS sistem gagal/diam > 4 detik, alamat dicari lewat `https://1.1.1.1/dns-query` lalu `https://8.8.8.8/resolve`. <br>• **Sertifikat Windows** ikut dipercaya (`rustls-tls-native-roots`), sehingga tetap jalan di balik antivirus yang memeriksa HTTPS. <br>• Batas waktu koneksi 10 → 25 detik; pesan *Kesalahan server* di Pengaturan kini menyebut penyebabnya. |
| **Dampak** | Pengguna tidak perlu lagi mengganti DNS atau mematikan IPv6. |

### 2.2 Firewall memblokir aplikasi / koneksi langsung

| | |
|---|---|
| **Gejala** | Muncul jendela *Windows Defender Firewall telah memblokir beberapa fitur*; bila ditolak, iPhone tidak bisa tersambung langsung lewat Wi-Fi sehingga video lewat internet (delay lebih tinggi). |
| **Perbaikan** | Installer menambahkan aturan masuk **"LensBridge"** untuk `lensbridge.exe` (UDP+TCP, semua profil) lewat API Windows Firewall (COM `INetFwPolicy2`). Uninstaller menghapusnya kembali. Pilihan ini bisa dimatikan di layar pertama installer. |

### 2.3 Delay dan gambar patah-patah

| Penyebab | Perbaikan |
|---|---|
| Encoder iPhone mulai di bitrate rendah lalu naik perlahan → buram beberapa detik pertama. | Jawaban SDP dari PC menyertakan `x-google-start-bitrate` dan `x-google-min-bitrate` sesuai pengaturan kualitas (`rtc::with_start_bitrate`). |
| Tunggu paket hilang tetap 70 ms. | Tunggu menyesuaikan RTT yang dilaporkan iPhone: `RTT×1,5 + 15 ms`, dibatasi 25–120 ms (`rtc::reorder_wait`). Di Wi-Fi lokal jeda lebih singkat. |
| Firewall memaksa video lewat internet. | Lihat 2.2. |
| Pengguna tidak tahu video lewat jalur lambat. | Control Panel menampilkan jalur (*P2P jaringan lokal* / *P2P internet* / *relay*) dan saran bila bukan jaringan lokal. |

Catatan: delay nol tidak mungkin secara fisik. Jalur tercepat adalah iPhone dan PC di Wi-Fi yang sama.

### 2.4 Installer lama

| | |
|---|---|
| **Masalah** | Installer hanya berupa kotak dialog Windows, tanpa ikon dan tanpa info versi; uninstall tidak menghapus data pengguna. |
| **Perbaikan** | Lihat bagian 3.3 dan 3.4. |

## 3. Fitur baru

### 3.1 Panel "Tampilan & Percantik" (Control Panel)

| Kontrol | Rentang | Keterangan |
|---|---|---|
| Haluskan kulit | 0–100 | Hanya pada warna kulit dan area datar; tepi (mata, rambut, garis wajah) tetap tajam. |
| Kecerahan | −50 – 50 | |
| Kontras | −50 – 50 | |
| Saturasi | −100 – 100 | |
| Kehangatan | −50 – 50 | Negatif = lebih dingin |
| Preset | Asli, Natural, Cerah, Lembut | |

* Diproses di PC (`desktop/app/src/look.rs`), multi-thread. Uji 1080p: ±0,5 ms/frame tanpa efek, ±10 ms/frame dengan semua efek (2 inti CPU; lebih cepat di laptop 4+ inti).
* Pratinjau di Control Panel = gambar yang diterima Zoom/Meet/OBS.
* Pengaturan tersimpan di `%APPDATA%\LensBridge\config.json` (kunci `look`).

### 3.2 Orientasi & tombol Landscape-kan

* Posisi iPhone (tegak/miring) dibaca dari sensor gerak iPhone (dikirim web kamera v1.5.0) dan ditampilkan di Control Panel.
* **Landscape-kan** (aktif secara default): hasil kamera selalu mendatar dan penuh.
  * iPhone dimiringkan dengan kunci rotasi aktif → gambar diputar otomatis.
  * iPhone tegak → gambar dipotong rapi menjadi 16:9.
* **Putar 90°**, **Cermin**, dan pilihan **Bingkai**: *Utuh (latar blur)*, *Penuh (dipotong)*, *Utuh (bingkai hitam)*.

### 3.3 Installer baru (`setupinstaller.exe` / `LensBridge-Setup.exe`)

* Jendela modern dengan ikon: **Pasang → progres per langkah → Selesai**.
* Pilihan: shortcut Desktop, izin Windows Firewall, buka setelah selesai.
* Mendeteksi versi terpasang: tombol berubah menjadi **Perbarui**; pengaturan pengguna tetap.
* Langkah: periksa sistem (Windows 11 build 22000+) → tutup aplikasi lama → salin file → pasang driver kamera → firewall → shortcut → daftar di *Aplikasi Windows*.
* Isi aplikasi dikompresi (deflate) di dalam installer → unduhan lebih kecil.
* Info versi (Properties › Details) dan ikon di `lensbridge.exe` dan installer.
* Bila PC tidak punya OpenGL (sebagian VM/remote desktop), installer otomatis memakai dialog Windows biasa.
* Mode senyap untuk admin: `setupinstaller.exe /S`.

### 3.4 Uninstaller (`uninstall.exe`)

* Dijalankan Windows dari **Pengaturan › Aplikasi › LensBridge › Copot pemasangan** (juga bisa dibuka langsung dari `C:\Program Files\LensBridge\uninstall.exe`).
* Tampilan sama dengan installer: konfirmasi → progres → selesai.
* Menghapus: aplikasi, kamera virtual *LensBridge Camera*, shortcut Start Menu & Desktop, aturan Windows Firewall, entri *Aplikasi Windows*, folder instalasi.
* **Hapus juga semua data & pengaturan** (dicentang secara default): `AppData\Roaming\LensBridge` dan `AppData\Local\LensBridge` milik setiap pengguna PC.
* Baris perintah: `uninstall.exe /S` (senyap), `uninstall.exe /S /KEEPDATA` (senyap, data disimpan).

### 3.5 Tanda tangan kode (opsional)

`desktop/build-windows.ps1` dan workflow `desktop-release` menandatangani `lensbridge.exe`, `lensbridge_vcam.dll`, dan installer bila secret `SIGN_PFX_BASE64` dan `SIGN_PFX_PASSWORD` diisi. Tanpa sertifikat, file tetap dibangun (tanpa tanda tangan) dan Windows SmartScreen masih bisa memberi peringatan.

## 4. Perubahan teknis

| File | Perubahan |
|---|---|
| `desktop/app/src/net.rs` | **Baru** – DNS-over-HTTPS, Happy Eyeballs, koneksi WebSocket/TLS. |
| `desktop/app/src/look.rs` | **Baru** – rotasi, cermin, bingkai, latar blur, haluskan kulit, LUT warna. |
| `desktop/app/src/video.rs` | Sink menerima NV12 yang sudah diproses; pratinjau dari hasil akhir. |
| `desktop/app/src/rtc.rs` | `with_start_bitrate`, `reorder_wait` adaptif. |
| `desktop/app/src/session.rs` | Memakai `net::connect_ws`; menerima orientasi & RTT dari iPhone. |
| `desktop/app/src/ui.rs` | Panel Tampilan & Percantik, logo, info jalur koneksi. |
| `desktop/app/build.rs`, `desktop/assets/` | **Baru** – ikon (`icon.ico`, PNG) dan info versi. |
| `desktop/installer/src/{steps,ui,win}.rs` | Installer/uninstaller baru, aturan firewall, hapus data pengguna. |
| `crates/lb-protocol/src/signal.rs` | `Status.orientation` (opsional; aman untuk versi lama). |
| `desktop/build-windows.ps1`, `.github/workflows/desktop-release.yml` | Tanda tangan opsional; catatan rilis = bagian versi ini dari `CHANGELOG.md`. |
| `Cargo.toml`, `VERSION`, `CHANGELOG.md` | 2.0.0 |

Server signaling (`signaling/`) tidak berubah.

## 5. Kompatibilitas

| Kombinasi | Hasil |
|---|---|
| Software 2.0.0 + iphone-web 1.5.0 | Semua fitur. |
| Software 2.0.0 + iphone-web 1.0.0 | Berfungsi; tanpa orientasi otomatis (Landscape-kan tetap memotong/memutar manual). |
| Software 1.0.0 + iphone-web 1.5.0 | Berfungsi; data orientasi diabaikan. |
| Software 1.0.0 yang sudah terpasang | Control Panel lama menampilkan *Versi baru 2.0.0 tersedia* (dari `latest.json`). Installer 2.0.0 memperbarui di tempat. |

Kebutuhan: Windows 11 build 22000+ 64-bit.

## 6. Cara merilis

```bash
cd system
git push
git tag desktop-v2.0.0
git push origin desktop-v2.0.0
```

Workflow `desktop-release` membangun installer di Windows (±10–15 menit), membuat GitHub Release, lalu memberi tahu download-web (bila secret `DOWNLOAD_WEB_TOKEN` diisi).

## 7. Pengujian yang dilakukan

| Uji | Hasil |
|---|---|
| Unit test workspace (protokol, PAKE, jaringan, efek gambar, rencana installer) | Lulus |
| Clippy `-D warnings` (Linux + jalur Windows) | Bersih |
| Pemeriksaan kompilasi kode Windows (app, driver, installer) | Bersih |
| End-to-end: server + PC headless + iPhone palsu (Rust) + JavaScript browser | Lulus (pairing, PIN salah ditolak, video 1280×720 terdekode, kode diganti setelah 3× PIN salah) |
| Chromium sungguhan → PC: H.264 dengan `x-google-start-bitrate` | Terdekode 1280×720 ±20 fps, proses PC ±2 ms |
| Happy Eyeballs dengan alamat "lubang hitam" | Tersambung lewat alamat kedua < 2 detik |
| Tampilan Control Panel, installer, uninstaller | Diperiksa lewat screenshot |

Belum diuji di PC Windows 11 dan iPhone sungguhan; lakukan uji manual setelah rilis.

## 8. Keterbatasan yang diketahui

* Peringatan SmartScreen/antivirus tetap muncul tanpa sertifikat code signing.
* Arah putar otomatis saat kunci rotasi aktif belum diuji di iPhone asli; bila terbalik gunakan **Putar 90°**.
* DNS-over-HTTPS memerlukan akses HTTPS ke 1.1.1.1 atau 8.8.8.8.
* Installer dan Control Panel memerlukan OpenGL; installer punya cadangan dialog, Control Panel belum.

## 9. Kembali ke versi sebelumnya

Copot pemasangan 2.0.0 (centang *Hapus juga semua data* bila ingin bersih), lalu pasang `setupinstaller.exe` dari rilis `desktop-v1.0.0`.
