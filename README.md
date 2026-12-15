# VoltGuard

Aplikasi desktop Windows ringan (Tauri v2 + Rust) buat otomatisasi Smart Plug
Tuya berdasarkan persentase baterai laptop & jadwal harian.

## Fitur

- Baca baterai Windows real-time (`GetSystemPowerStatus`, native Win32 API).
- Kontrol Tuya **LAN lokal** (protokol v3.3, AES-ECB) sebagai jalur utama —
  latensi rendah, gak lewat internet.
- Fallback otomatis ke **Tuya Cloud OpenAPI** kalau LAN gagal, atau device
  pakai protokol v3.4/v3.5 (negosiasi session key v3.4/v3.5 belum
  diimplementasikan di modul LAN — lihat bagian Keterbatasan).
- Auto-scan device Tuya di jaringan lokal (UDP broadcast discovery).
- Aturan ON/OFF berbasis ambang baterai + preset cepat (20–80%, 30–85%, 15–95%).
- Jeda anti-bouncing (cooldown) & tahan manual (override) saat saklar diubah
  tangan.
- Auto-OFF saat laptop Sleep/Hibernate/Shutdown (`WM_POWERBROADCAST`).
- Jadwal ON/OFF harian + "Prioritaskan Batas Aman Baterai" biar gak overcharge
  walau jadwal minta ON.
- Minimize ke System Tray Windows, tetap jalan di latar belakang.
- Local Key & Access Secret Tuya dienkripsi pakai Windows DPAPI di disk
  (`%APPDATA%\VoltGuard\config.json`), bukan plaintext.

## Keterbatasan saat ini (jujur, biar gak salah ekspektasi)

- **Protokol LAN v3.3 belum pernah diuji ke device fisik.** Byte-level
  framingnya ditulis sesuai spesifikasi publik yang dipakai proyek
  open-source (tuyapi/tinytuya), tapi kemungkinan ada penyesuaian kecil
  dibutuhkan saat tes pertama ke smart plug asli. Kalau gagal, cek bagian
  Troubleshooting di bawah.
- **v3.4 / v3.5 LAN belum didukung** (butuh negosiasi session key
  HMAC-SHA256 + AES-GCM yang belum diimplementasikan). Device dengan versi
  ini otomatis lewat Cloud API — pastikan isi juga Access ID/Secret di
  pengaturan Cloud.
- Suhu & voltase baterai **sengaja tidak ditampilkan** — Windows gak punya
  API standar yang reliable buat itu di semua laptop (mockup awal dari
  Gemini menampilkan angka ini tapi itu data contoh, bukan baca asli).
- UI saat ini fokus ke satu device utama (Smart Plug charger). Manajemen
  multi-device (switch antar Smart Plug & Lampu) sudah ada di backend
  (`kind: "plug" | "lamp"`, DPS 1 vs DPS 20) tapi belum ada device-picker di
  UI — masih kontrol device pertama di daftar.

## Cara ambil Local Key & Device ID (Tuya LAN)

1. Install app **Smart Life** / **Tuya Smart**, tambahkan smart plug seperti biasa.
2. Daftar jadi Tuya IoT Developer di https://iot.tuya.com → buat **Cloud Project**.
3. Di project itu, buka **Devices → Link Tuya App Account**, scan QR dari app
   Smart Life kamu buat link akun.
4. Device yang udah ditambah di app bakal muncul di list. Klik device →
   lihat **Device ID** dan **Local Key** di tab "Device Information".
5. IP lokal device bisa dilihat dari pengaturan router, atau pakai tombol
   **Scan LAN** di aplikasi VoltGuard (auto-scan broadcast UDP).

## Cara ambil Access ID/Secret (Tuya Cloud, buat fallback)

1. Di Cloud Project yang sama (langkah 2 di atas), buka tab **Overview**.
2. **Access ID/Client ID** dan **Access Secret/Client Secret** ada di sana.
3. Pastikan project kamu subscribe API **"IoT Core"** (gratis, trial
   biasanya cukup) di tab **Service API**, kalau belum otomatis gagal fallback.
4. Pilih **Data Center** sesuai region akun Smart Life kamu (biasanya
   Central Europe/EU kalau daftar dari Indonesia — cek di app Smart Life →
   Me → Settings → Account and Security).

## Menjalankan di mode development

```powershell
npm install
npm run tauri dev
```

## Build installer .exe

```powershell
npm run tauri build
```

Installer (NSIS/MSI) ada di `src-tauri/target/release/bundle/`.

## Struktur Modul Backend (`src-tauri/src/`)

| File | Tanggung jawab |
|---|---|
| `battery_monitor.rs` | Baca status baterai Windows native |
| `tuya/lan.rs` | Protokol Tuya LAN v3.3 (TCP port 6668) |
| `tuya/discovery.rs` | Auto-scan device via UDP broadcast |
| `tuya/cloud.rs` | Tuya OpenAPI Cloud (fallback) |
| `devices.rs` | Orkestrasi LAN-dulu-baru-Cloud per device |
| `scheduler.rs` | Logika murni: aturan baterai, cooldown, jadwal |
| `power_events.rs` | Hook `WM_POWERBROADCAST` (Sleep/Shutdown) |
| `tray_manager.rs` | System tray icon & menu |
| `config.rs` | Load/save config JSON + enkripsi DPAPI |

## Troubleshooting LAN

Kalau tombol "Tes Koneksi" di pengaturan perangkat gagal terus padahal IP
benar:
- Pastikan smart plug & laptop di jaringan WiFi yang sama (bukan guest network).
- Device harus pakai protokol **v3.3** — kalau default-nya v3.4, LAN belum
  didukung, pakai jalur Cloud (isi Access ID/Secret).
- Kalau koneksi TCP port 6668 jalan tapi kontrol ON/OFF gak ngaruh ke
  device fisik, kemungkinan ada mismatch di format paket (lihat
  `tuya/lan.rs`) — laporkan biar diperbaiki iteratif, nanti dicocokkan ke
  behavior device asli.
