# VoltGuard

Aplikasi desktop Windows ringan (Tauri v2 + Rust) buat otomatisasi Smart Plug
Tuya berdasarkan persentase baterai laptop & jadwal harian.

## Fitur

- Baca baterai Windows real-time (`GetSystemPowerStatus`, native Win32 API).
- **Setup sekali klik**: isi Access ID/Secret Tuya Cloud sekali, VoltGuard ambil
  semua perangkat + Local Key, cari IP & versi protokol lewat scan WiFi, dan
  deteksi region data center sendiri. Tidak perlu salin Device ID/Local Key manual.
- Kontrol Tuya **LAN lokal** (protokol v3.3, AES-ECB) sebagai jalur utama,
  fallback otomatis ke **Tuya Cloud OpenAPI**.
- **Status asli plug disinkron** tiap 60 detik. Kalau saklar diubah dari app
  Smart Life atau tombol fisik, otomatisasi dijeda sesuai "Tahan Manual".
- **IP berubah? Otomatis dicari ulang** lewat broadcast LAN dan disimpan.
- Aturan ON/OFF berbasis ambang baterai + preset cepat, jeda anti-bouncing,
  jeda otomatis 45 detik setelah perintah gagal (tidak membanjiri jaringan).
- Auto-OFF saat laptop Sleep/Shutdown: Windows ditahan maks 4 detik sampai
  perintah OFF terkirim.
- Jadwal ON/OFF harian dengan filter hari (Setiap Hari / Sen–Jum / Sab–Min) +
  "Prioritaskan Batas Aman Baterai".
- Banyak perangkat: pilih perangkat aktif di header, hapus perangkat, log aktivitas.
- Jalan otomatis saat login Windows (langsung diam di System Tray).
- Local Key & Access Secret dienkripsi Windows DPAPI di disk
  (`%APPDATA%\VoltGuard\config.json`), disimpan atomik (tidak korup saat mati listrik).

## Perbaikan bug penting (v0.2)

- **Kontrol LAN selalu "gagal" padahal plug merespons.** Plug v3.3 membalas
  CONTROL (cmd 7) dengan frame STATUS (cmd 8) berisi retcode 4 byte + header
  `"3.3"` + ciphertext. Parser lama tidak membuang retcode + header, jadi data
  83 byte (bukan kelipatan 16) dikirim ke AES dan dekripsi selalu gagal. Kini
  frame dibaca utuh lewat `tuya/frame.rs`, cmd 8 diterima sebagai sukses.
- **Scan LAN selalu kosong.** Kunci broadcast seharusnya MD5("yGAdlopoPVldABfn"),
  dan payload harus dipotong sesuai frame 55AA.
- **Plug yang sudah ON saat app dibuka tidak pernah dimatikan** (status awal
  dianggap OFF). Kini status dibaca dari device.
- Pengaturan DPS per perangkat (lampu = 20) sebelumnya diabaikan.
- Filter hari di jadwal sebelumnya diabaikan.
- Config lama yang gagal dibaca sebelumnya diganti default → daftar perangkat hilang.
- **Balasan STATUS v3.3 terbaca sebagai "key salah" (bad_key).** 12 byte
  setelah `"3.3"` berisi nomor urut dari plug (mis. `000000000000b2e900000001`),
  bukan nol. Parser lama hanya membuang header kalau 12 byte itu nol, jadi
  ciphertext ikut header dan dekripsi gagal padahal plug sudah menjalankan
  perintah. Kini 15 byte header selalu dibuang tanpa memeriksa isinya.
- **OFF harus ditekan berkali-kali.** Setelah perintah gagal, UI memakai state
  lama. Kini setiap perintah diikuti DP_QUERY, toggle membaca state plug dulu,
  dan kalau state belum diketahui muncul dua tombol ON dan OFF.

## Keterbatasan saat ini

- **v3.4 / v3.5 LAN belum didukung** (butuh negosiasi session key). Perangkat
  versi ini otomatis lewat Cloud API.
- Local Key hanya bisa diambil dari Tuya Cloud (aturan Tuya), jadi setup
  pertama tetap butuh Access ID/Secret dari akun Tuya IoT gratis.
- UI masih memuat Tailwind & font dari CDN, jadi tampilan butuh internet saat
  app dibuka. Logika otomatisasi tetap jalan tanpa internet.
- Suhu & voltase baterai sengaja tidak ditampilkan (Windows tidak punya API
  standar yang reliable).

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

## Tes

```powershell
cd src-tauri
cargo test
```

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
| `tuya/frame.rs` | Framing paket 55AA (murni, dites unit) |
| `tuya/lan.rs` | Protokol Tuya LAN v3.3 (TCP port 6668) |
| `tuya/discovery.rs` | Auto-scan device via UDP broadcast |
| `tuya/cloud.rs` | Tuya OpenAPI: impor perangkat, deteksi region, fallback |
| `autostart.rs` | Jalan otomatis saat login Windows |
| `devices.rs` | Orkestrasi LAN-dulu-baru-Cloud per device |
| `scheduler.rs` | Logika murni: aturan baterai, cooldown, jadwal |
| `battery_source.rs` | Satu sumber level baterai: asli atau simulasi |
| `power_events.rs` | Hook `WM_POWERBROADCAST` (Sleep/Shutdown) |
| `tray_manager.rs` | System tray icon & menu |
| `config.rs` | Load/save config JSON + enkripsi DPAPI |
| `tuya/mock.rs` | Plug palsu v3.3 untuk tes dan mode `--mock-tuya` |
| `logging.rs`, `log_rotate.rs` | Log file bergilir + log langsung ke UI |

## Diagnostik dan log

Tab **Diagnostik** berisi ringkasan (IP, versi, Local Key terbaca atau tidak
beserta panjangnya, koneksi aktif, sukses terakhir), tombol **Tes koneksi**,
**Query status**, **Kirim ON/OFF**, **Coba semua versi protokol**, dan log
langsung dengan filter level, Salin, Ekspor log, Buka folder.

- File log: `%APPDATA%\VoltGuard\logs\voltguard.log` (maks 5 file × 2 MB).
- Level log bisa diatur lewat env `VOLTGUARD_LOG`, contoh `VOLTGUARD_LOG=trace`.
- Setiap frame TX/RX dicatat dalam hex penuh, cmd, seq, retcode, hasil CRC,
  payload hasil dekripsi, dan alasan kalau frame ditolak.
- Local Key **tidak pernah** dicatat, hanya `ab…yz (16 karakter)`.

Kode error LAN yang muncul di toast/log: `connection_refused`, `connect_timeout`,
`reply_timeout`, `network`, `bad_crc`, `bad_key`, `closed_early`,
`device_error`, `unrecognized_reply`, `invalid_key`, `unsupported_version`.

### Simulasi baterai (plug asli ikut ON/OFF)

Di tab Diagnostik, nyalakan **Mode Simulasi Baterai**, geser slider 0-100%,
lalu lepas. Nilai itu masuk ke loop otomatisasi yang sama dengan baterai asli:
ON saat ≤ batas ON, OFF saat ≥ batas OFF, jadwal tetap berlaku. Cooldown dan
Tahan Manual dilewati, tapi jarak antar perintah minimal 2 detik. Panel
menampilkan tiap evaluasi (level, alasan, perintah, hasil, state plug dari
DP_QUERY) dan log memakai tag `[SIM]`. Simulasi mati sendiri setelah 10 menit
tanpa perubahan atau saat jendela ditutup, lalu kembali ke baterai asli.

Catatan: slider batas ON/OFF di tab Baterai hanya mengubah batas, bukan level
baterai, dan sebelumnya baru berlaku di tick berikutnya serta tertahan cooldown.
Pilihan Mengisi/Pakai baterai hanya untuk tampilan; aturan memakai persen saja.

### Mode simulasi (tanpa plug asli)

```powershell
$env:VOLTGUARD_MOCK_TUYA=1; npm run tauri dev
```

Aplikasi menambah perangkat sementara "Plug Simulasi" di 127.0.0.1 yang
meniru plug v3.3 (balasan cmd 8 dengan seq 0, frame dipecah 2 paket TCP).
Perangkat ini tidak disimpan ke config.

## Troubleshooting LAN

Kalau tombol "Tes Koneksi" di pengaturan perangkat gagal terus padahal IP
benar:
- Pastikan smart plug & laptop di jaringan WiFi yang sama (bukan guest network).
- Device harus pakai protokol **v3.3** — kalau default-nya v3.4, LAN belum
  didukung, pakai jalur Cloud (isi Access ID/Secret).
- Kalau kontrol ON/OFF gagal, buka tab Diagnostik → Kirim ON, lalu
  **Ekspor log** dan kirim file-nya. Isinya sudah aman (tanpa Local Key).
