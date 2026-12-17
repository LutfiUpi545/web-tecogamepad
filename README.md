# TecoGamePad Web — Native PICO PARK Protocol Web Controller

Versi web **zero-install** yang **100% kompatibel dengan protokol asli TecoGamePad** (hasil reverse-engineering `TecoGamePad v1.02`) sehingga bisa langsung terhubung ke **PICO PARK / PICO PARK 2 / PICO PARK: Classic Edition / SONIC PICO PARK** di PC **tanpa install APK di HP pemain, tanpa hosting online, dan tanpa install Node.js/Python/ViGEmBus di PC!**

## Cara Pakai (Super Simpel — 1 File `.exe` ~437 KB!)
1. Download **`TecoWebBridge.exe`** dari tab **Releases** (atau build sendiri dari folder `bridge-rs/`).
2. Double-click **`TecoWebBridge.exe`** di PC yang menjalankan PICO PARK — browser otomatis membuka halaman **Host QR (`http://127.0.0.1:8765/host`)**.
3. Buka **PICO PARK / PICO PARK 2 / SONIC PICO PARK** di PC.
4. Semua pemain (HP Android, iPhone, iPad, Tablet, Laptop) di Wi-Fi / Hotspot yang sama cukup **scan QR Code** dari browser → otomatis masuk mode **fullscreen landscape** → tulisan berubah menjadi **`Connected`** → langsung main!

> **Alternatif (Developer / Node.js):** Jalankan `node server/index.js` lalu buka `http://127.0.0.1:8765/host`.

## Fitur Utama
- **UI Identik TecoGamePad Asli**: Latar `#FFFFFF`, highlight tekan `#BFFFE9`, 4 kotak D-Pad kiri, 2 tombol tinggi B/A kanan, tombol START tengah bawah, status `Connected` / `Connecting...` di atas, tanpa elemen tambahan.
- **Landscape-Only & Auto Fullscreen Mobile**: Selalu tampil horizontal (tidak pernah ditumpuk portrait atau diputar paksa via CSS), otomatis masuk fullscreen landscape pada sentuhan pertama di HP.
- **Muscle-Memory Touch UX**: Area hitbox tak terlihat diperluas di sekitar D-Pad, B/A, dan START dengan prioritas akurat pada tiap kotak visual agar nyaman dipakai tanpa melihat layar HP.
- **Deteksi Input Otomatis (Aktif Bersamaan Tanpa Ganti Mode)**:
  - **Touchscreen**: Multi-touch independen per jari.
  - **Keyboard**: `WASD` / panah (D-Pad), `Space`/`Z`/`K` (A), `X`/`J`/`Shift`/`Backspace` (B), `Enter`/`Esc` (START).
  - **HID / Gamepad Fisik**: Otomatis aktif via Standard Gamepad API (Xbox, PS4/DualSense, Switch Pro/Joy-Con, 8BitDo, USB/Bluetooth HID) + WebHID.
- **Host Slot Management (`/host`)**: Pindah/tukar slot antar HP (**Live Swap `P1`–`P8`** tanpa putus koneksi dari PICO PARK), **Mute/Unmute** sementara, dan **Kick** langsung dari browser PC sementara layar HP (`/`) tetap polos identik TecoGamePad asli.
- **Ultra-Ringan (Pure Rust, Zero External Crates)**: [`bridge-rs/`](bridge-rs/) dikompilasi menjadi single binary `TecoWebBridge.exe` (~330–440 KB) dengan seluruh aset web (`public/`) tertanam langsung di dalamnya.

## Spesifikasi Protokol Asli TecoGamePad
- **Auto-Discovery UDP (`61515`, source port `12342`)**: Mengirim 16-byte `PacketCommon` Ping (`size=16`, `tag=0xABCD`, `main=0`, `sub=0`) ke `127.0.0.1:61515` & broadcast LAN `255.255.255.255:61515`.
- **Sesi Koneksi TCP (`61516`)**: Setelah PICO PARK membalas UDP Ping, tiap slot pemain (P1–P8) membuka sesi TCP permanen ke port `61516` dengan alamat loopback unik (`127.0.0.1`..`127.0.0.8`) agar PICO PARK mendeteksi hingga 8 perangkat terpisah.
- **Paket Input UDP (`61515`, source port `12343`)**: Mengirim 20-byte `PacketInput1` (`size=20`, `tag=0xABCD`, `main=1`, `sub=0`, `id=m_time++`, `key=bitmask`) sebanyak **3× berturut-turut** pada setiap perubahan tombol + keepalive tiap `1.0` detik (`FORCE_SEND_SEC`).
- **Bitmask Tombol Asli**: `UP=0x01`, `DOWN=0x02`, `LEFT=0x04`, `RIGHT=0x08`, `START=0x10`, `A=0x40`, `B=0x80`.

## Build dari Source (Rust)
```bash
# Linux / macOS
cargo build --release --manifest-path bridge-rs/Cargo.toml

# Cross-compile Windows x64 (.exe) dari Linux
cargo build --release --target x86_64-pc-windows-gnu --manifest-path bridge-rs/Cargo.toml
```

## Verifikasi End-to-End
```bash
node test/verify_rust_binary.js
npm test
```

## Keamanan & Verifikasi Binary (`TecoWebBridge.exe`)
- Seluruh file release **`TecoWebBridge.exe`** dan **`TecoWebBridge-linux`** dikompilasi otomatis langsung dari source code publik melalui GitHub Actions ([`.github/workflows/release.yml`](.github/workflows/release.yml)) dan dilengkapi **`SHA256SUMS.txt`**.
- `TecoWebBridge.exe` berjalan sebagai user biasa (`asInvoker`, tidak memerlukan hak Administrator) dan hanya membuka port lokal LAN/loopback.
- Bila Windows SmartScreen menampilkan peringatan *"Unknown publisher"* (wajar untuk binary open-source tanpa sertifikat berbayar), klik **More info → Run anyway**, atau build langsung dari folder [`bridge-rs/`](bridge-rs/).

## Lisensi & Disclaimer
Dirilis di bawah **[MIT License](LICENSE)** — Copyright (c) 2026 LutfiUpi545.

> Proyek ini adalah implementasi open-source independen dan tidak berafiliasi dengan TECOPARK maupun SEGA. *PICO PARK*, *TecoGamePad*, dan *SONIC* adalah merek dagang pemilik masing-masing.
