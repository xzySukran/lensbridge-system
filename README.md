# system – sistem & server LensBridge

Semua kode Rust: server yang menghubungkan PC dan iPhone, software Control Panel, driver kamera virtual, dan installer.

```
crates/lb-protocol   PAKE (CPace/ristretto255), kanal AES-256-GCM, format pesan, VideoSettings
crates/lb-frame      shared memory NV12 antara aplikasi dan driver + scaling
signaling/           server signaling Cloudflare Worker + Durable Objects (Rust → WASM)  → "lensbridge-signal"
server-selfhost/     alternatif server signaling di VPS sendiri (axum) + deploy/ (Docker, Caddy, coturn)
desktop/app/         lensbridge.exe – Control Panel (egui), WebRTC, decoder H.264, cek pembaruan
desktop/vcam/        lensbridge_vcam.dll – kamera virtual Media Foundation (Windows 11 Frame Server)
desktop/installer/   setupinstaller.exe – menanam app + driver, memasang & mendaftarkan semuanya
desktop/build-windows.ps1
docs/PROTOCOL.md     spesifikasi protokol (byte-per-byte)
tests/run-e2e.sh     uji end-to-end (butuh ../iphone-web)
```

Versi software PC: `VERSION` = `version` di `Cargo.toml` (CI memeriksa keduanya sama). Catatan rilis: `CHANGELOG.md` (dipakai sebagai isi GitHub Release).

## Server signaling (Cloudflare)

```bash
cd signaling
rustup target add wasm32-unknown-unknown
npx wrangler login
npx wrangler deploy
# opsional, relay TURN untuk jaringan seluler yang ketat:
npx wrangler secret put TURN_KEY_ID
npx wrangler secret put TURN_KEY_API_TOKEN
```

* Satu Durable Object per kode ruang, dibuat di lokasi Cloudflare terdekat dengan PC.
* Memakai WebSocket Hibernation dan auto-response untuk keep-alive, jadi Durable Object tidak terkena biaya durasi saat idle. Paket gratis cukup.
* Tidak pernah melihat PIN, kunci, SDP, atau kandidat ICE; hanya me-relay pesan terenkripsi.
* `ALLOWED_ORIGINS` membatasi halaman browser yang boleh memakai server ini.

## Software PC

```powershell
.\desktop\build-windows.ps1 -Server wss://lensbridge-signal.<akun>.workers.dev/ws `
    -Phone https://lensbridge-cam.<akun>.workers.dev/ -Update https://lensbridge.<akun>.workers.dev/latest.json
# hasil: target\release\setupinstaller.exe
```

`setupinstaller.exe`:
* meminta hak administrator, lalu memeriksa Windows 11 (build ≥ 22000);
* menutup aplikasi lama, menyalin `lensbridge.exe` + `lensbridge_vcam.dll` ke `C:\Program Files\LensBridge` (file yang terkunci diganti saat restart);
* mendaftarkan driver kamera (`regsvr32`), membuat shortcut di Start Menu, dan entri di **Pengaturan › Aplikasi**;
* opsi `/S` untuk pemasangan senyap; `uninstall.exe --uninstall` untuk menghapus.

Control Panel (mirip iVCam): setelah iPhone tersambung, atur **Resolusi** (360p–1080p), **Frame rate** (15/24/30/60), dan **Kualitas** (Rendah/Sedang/Tinggi/Maksimal). Perubahan langsung dikirim ke iPhone lewat kanal terenkripsi dan disimpan untuk sesi berikutnya. Kamera virtual menawarkan setiap resolusi pada 30 dan 60 fps kepada aplikasi.

## Pengujian

```bash
cargo test --workspace --exclude lensbridge-vcam --exclude setupinstaller
./tests/run-e2e.sh
```

Type-check kode Windows dari Linux/macOS membutuhkan salinan crate `windows` tanpa `#![cfg(windows)]` (lihat patch di CI). Di Windows cukup `cargo build`.


## Lisensi

[MIT](./LICENSE) © 2026 Muhammad Sukran.
