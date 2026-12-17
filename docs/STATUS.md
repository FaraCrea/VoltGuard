# VoltGuard — Status

**Versi:** v0.2.0 (`master`, semua branch kerja sudah di-merge & dihapus)

## Status sekarang
- Build dev & release (`npm run tauri build`) sukses, exe/msi jalan.
- Fitur jadi: battery monitor, Tuya LAN v3.3 + Cloud fallback, Impor Device dari Cloud (sekali isi Access ID/Secret, semua device ke-import termasuk Local Key), scheduler harian + jadwal daya PC (shutdown/restart/sleep), log aktivitas (auto-rotate, aman gak penuh), auto-off saat sleep/shutdown (WM_QUERYENDSESSION, nunggu maks 4 detik), tray icon custom (bolt kuning).
- PC dev ini (`D:\Claude\VoltGuard`) config `%APPDATA%\VoltGuard\config.json` sudah ada 1 device ("Laptop", Device ID `eb23fe8267202086bepgat`, Local Key tersimpan), tapi **IP kosong & Cloud belum diisi** — PC ini BEDA JARINGAN dari plug aslinya, jadi LAN/Cloud belum bisa dites di sini.

## Sedang dikerjakan
- Belum ada (menunggu tes nyata di laptop yang 1 jaringan sama plug).

## Tertunda
- Install `VoltGuard_0.2.0_x64-setup.exe` di laptop yang 1 WiFi sama smart plug → klik "Scan LAN" atau isi IP manual → Tes Koneksi.
- Isi Access Secret (dari iot.tuya.com → project VoltGuard → Overview → ikon mata, sempat kejebak butuh reveal manual) → pakai tombol "Impor dari Cloud" biar device lain (lampu dll) otomatis ke-import, gak perlu input manual lagi.
- Deteksi ON/OFF via tombol fisik di plug (desync status) — belum diimplementasi, baru log sumber "Manual"/"Jadwal"/otomatis-baterai.

## Gotcha
- Jalanin app pakai `npm run tauri dev` / hasil build installer — JANGAN double-click `voltguard.exe` di `target/debug` langsung (gagal connect ke dev server lokal).
- Data Center Tuya akun: **Western America** (bukan Indonesia — Indonesia gak punya DC sendiri).
- Project Tuya "VoltGuard" di iot.tuya.com, Access ID: `vt7w7kwxkgqdndm45dj5`. Butuh subscribe API "IoT Core" dulu (sekali) biar API Explorer/Import Cloud jalan.
- Device Tuya WAJIB connect WiFi via app Smart Life dulu sebelum bisa discan LAN di VoltGuard (bukan fitur pairing WiFi baru).
