# TecoGamePad Web — Native PICO PARK Protocol Web Controller

Versi web **zero-install** yang **100% kompatibel dengan protokol asli TecoGamePad** (hasil analisis `TecoGamePad v1.02`) sehingga bisa langsung terhubung ke **PICO PARK / PICO PARK 2 / PICO PARK: Classic Edition** di PC **tanpa install APK di HP pemain dan tanpa install driver virtual gamepad (ViGEmBus) di PC!**

## Spesifikasi Protokol Asli TecoGamePad (Sudah Diimplementasikan)
- **Auto-Discovery UDP (`61515`)**: Mengirim 16-byte `PacketCommon` Ping (`size=16`, `tag=0xABCD`, `main=0`, `sub=0`) ke `127.0.0.1:61515` & broadcast LAN `255.255.255.255:61515`.
- **Sesi Koneksi TCP (`61516`)**: Setelah PICO PARK membalas UDP Ping, tiap slot pemain (P1–P8) membuka sesi TCP permanen ke port `61516` dengan alamat loopback unik (`127.0.0.1`..`127.0.0.8` di Windows/Linux) agar PICO PARK mendeteksi hingga 8 perangkat terpisah.
- **Paket Input UDP (`61515`)**: Mengirim 20-byte `PacketInput1` (`size=20`, `tag=0xABCD`, `main=1`, `sub=0`, `id=m_time++`, `key=bitmask`) sebanyak **3× berturut-turut** di setiap perubahan tombol + keepalive tiap `1.0` detik (`FORCE_SEND_SEC`).
- **Bitmask Tombol Asli**: `UP=0x01`, `DOWN=0x02`, `LEFT=0x04`, `RIGHT=0x08`, `START=0x10`, `A=0x40`, `B=0x80`.

## Cara Pakai (Super Simpel — Tanpa Install Driver / APK!)
1. Di PC yang membuka PICO PARK, jalankan:
   ```bash
   node server/index.js
   ```
2. Buka PICO PARK seperti biasa di PC tersebut.
3. Buka `http://127.0.0.1:8765/host` di browser PC untuk memunculkan **QR Code**.
4. Semua pemain (HP Android, iPhone, iPad, Tablet, Laptop) di Wi-Fi / Hotspot yang sama cukup **scan QR Code** dari browser → tulisan berubah menjadi **`Connected`** → langsung main!

## Input Otomatis (Aktif Bersamaan Tanpa Ganti Mode)
- **Touchscreen**: Tampilan putih polos + highlight `#BFFFE9` persis TecoGamePad asli, dengan **hitbox margin luas (*muscle-memory*)** di sekitar D-Pad, B/A, dan START agar nyaman ditekan sambil fokus melihat layar laptop.
- **Keyboard**: `WASD` / panah (D-Pad), `Space`/`Z`/`K` (A), `X`/`J`/`Shift`/`Backspace` (B), `Enter`/`Esc` (START).
- **HID / Gamepad Fisik**: Otomatis aktif via Standard Gamepad API (Xbox, PS4/DualSense, Switch Pro/Joy-Con, 8BitDo, USB/Bluetooth HID) + WebHID auto-attach.
