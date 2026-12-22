# Changelog – system

## 2.0.0 – 2026-12-22

**Percantik & orientasi**
- Panel baru "Tampilan & Percantik": haluskan kulit (hanya area kulit, tepi tetap tajam), kecerahan, kontras, saturasi, kehangatan, preset Asli/Natural/Cerah/Lembut. Diproses di PC, multi-thread; pratinjau = gambar yang diterima Zoom/Meet/OBS.
- Orientasi iPhone (sensor gerak) tampil di Control Panel. Tombol **Landscape-kan**: hasil selalu mendatar dan penuh (diputar otomatis bila kunci rotasi aktif, atau dipotong rapi bila iPhone tegak). Putar 90°, Cermin, dan pilihan bingkai (latar blur / penuh / bingkai hitam).

**Delay & kejernihan**
- Encoder iPhone diminta langsung mulai di bitrate target (gambar tajam sejak detik pertama, tanpa fase buram).
- Waktu tunggu paket hilang menyesuaikan RTT (lebih singkat di Wi-Fi lokal = lebih sedikit jeda).
- Control Panel menunjukkan jalur koneksi dan saran bila video lewat internet/relay.
- Installer menambahkan aturan Windows Firewall sehingga iPhone bisa tersambung langsung lewat Wi-Fi (jalur tercepat) tanpa jendela peringatan.

**Jaringan bermasalah** (tanpa mengubah pengaturan Windows)
- IPv4 dan IPv6 dicoba bersamaan (Happy Eyeballs): IPv6 rusak tidak lagi membuat "Server offline".
- Bila DNS biasa diblokir/tidak menjawab, alamat server dicari lewat DNS-over-HTTPS (Cloudflare 1.1.1.1, Google 8.8.8.8).
- Sertifikat dari Windows ikut dipercaya (berfungsi di balik antivirus yang memeriksa HTTPS). Pesan "Kesalahan server" lebih jelas.

**Installer & uninstaller**
- Ikon aplikasi baru, info versi di file (Properties › Details).
- Installer modern bergaya aplikasi masa kini: pilihan shortcut Desktop, izin firewall, buka setelah selesai; progres per langkah; mendeteksi pembaruan.
- `uninstall.exe` dengan tampilan yang sama, dijalankan Windows dari Pengaturan › Aplikasi: menghapus aplikasi, kamera virtual, shortcut, aturan firewall, entri Aplikasi, dan (bila dipilih, default) semua data & pengaturan di AppData setiap pengguna. Mode senyap: `/S`, simpan data: `/KEEPDATA`.
- Isi installer dikompresi (unduhan lebih kecil). Tanda tangan kode opsional di workflow rilis (secret `SIGN_PFX_BASE64` + `SIGN_PFX_PASSWORD`).

## 1.0.0 – 2026-12-21

- Server signaling Cloudflare Worker + Durable Objects (WebSocket Hibernation, TURN Cloudflare opsional).
- Control Panel: pengaturan resolusi / frame rate / kualitas ala iVCam, URL halaman iPhone terpisah, cek pembaruan.
- Kamera virtual: mode 30 dan 60 fps untuk 360p–1080p.
- `setupinstaller.exe`: satu file memasang aplikasi + driver kamera, uninstall lewat Pengaturan › Aplikasi.
