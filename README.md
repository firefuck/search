# search-gateway

Satu pintu MCP ke semua layanan [TinyFish](https://docs.tinyfish.ai) untuk agen seperti
C-lite, Hermes dan OpenClaw. Gateway tersambung ke MCP resmi TinyFish
(`https://agent.tinyfish.ai/mcp`) dan meneruskan daftar tool serta setiap panggilan.

## Yang dilakukan

- **Kunci TinyFish tanpa batas jumlah.** Kunci bisa ditulis di `gateway.toml` (nilainya
  dari `.env`) atau ditambahkan manual lewat dashboard dan perintah `upstream add`. Semua
  kunci masuk satu urutan fallback yang bisa diubah, dan tiap kunci bisa dinonaktifkan
  tanpa dihapus. Kunci manual disimpan di basis data gateway (file dibuat hanya bisa
  dibaca pemiliknya) dan hanya tampil sebagai empat karakter terakhirnya.
- **Fallback kunci.** Kunci TinyFish dipakai berurutan, bukan bergantian. Kunci utama
  dipakai selama sehat. Kalau gagal, panggilan baru pindah ke kunci berikutnya dan kunci
  yang gagal diistirahatkan dulu:

  | Kegagalan dari TinyFish | Istirahat | Lingkup |
  |---|---|---|
  | 401 / `INVALID_API_KEY` | minimal 1 jam | seluruh kunci |
  | 402 / `INSUFFICIENT_CREDITS`, `BILLING_REJECTED` | `cooldown_secs` | seluruh kunci |
  | `FREE_ALLOWANCE_EXHAUSTED` | sampai 00:00 UTC | satu layanan (misalnya search) |
  | 429 / `RATE_LIMIT_EXCEEDED` | `Retry-After`, atau 60 detik | satu layanan |
  | 403 / `FORBIDDEN` | `cooldown_secs` | satu layanan |
  | 502–504, `BACKEND_UNAVAILABLE`, server tidak terjangkau | `Retry-After` atau `cooldown_secs` | seluruh kunci |
  | 500, timeout, koneksi putus | hanya untuk tool baca (search, fetch, get_*, list_*) | seluruh kunci |
  | `INVALID_INPUT`, `NOT_FOUND`, kegagalan tugas | tidak pindah kunci | |

  Error 500 dan timeout tidak diulang di kunci lain untuk tool yang membuat sesuatu
  (run, monitor, dataset, research), karena TinyFish mungkin sudah membuatnya dan
  mengulangnya bisa membuat dua kali.
- **Saldo minimum.** Saldo tiap kunci dibaca berkala lewat `GET /v1/wallet`. Kunci yang
  saldonya di bawah `min_balance_usd` dilewati untuk layanan berbayar, tapi tetap dipakai
  untuk search dan fetch yang gratis di Hobby.
- **Pin ke kunci pembuat.** Run agent, deep research, monitor, dataset, sesi browser dan
  profil tercatat di akun kunci yang membuatnya. Gateway mencatat setiap ID dari hasil
  tool di SQLite, dan panggilan lanjutan (`get_run`, `cancel_monitor`, `get_dataset_rows`,
  dan seterusnya) selalu lewat kunci itu, tanpa fallback. ID yang belum dikenal
  (dibuat sebelum gateway dipakai) dicari di tiap akun lalu dicatat.
  `batch_status` dan `batch_cancel` dengan run dari beberapa akun dipecah per akun.
- **Tool daftar dan saldo dari semua akun.** `list_runs`, `list_monitors`,
  `list_datasets`, `list_deep_research`, `list_profiles`, `list_browser_sessions`,
  `get_search_usage`, `list_fetch_usage` dan `get_wallet` memanggil semua akun dan
  menggabungkan hasilnya dengan judul per akun. Parameter tambahan `akun` memilih satu
  akun saja, dan wajib untuk halaman lanjutan (`cursor`).
- **Blok tool.** `top_up_wallet` selalu diblok, jadi agen tidak bisa menambah saldo
  sendiri. Tool lain bisa ditambahkan di `[tools] blocked`.

- **Kunci per agen.** Tiap agen (C-lite, Hermes, OpenClaw) punya kunci gateway sendiri
  (`sgw_...`). Kunci TinyFish asli tidak pernah keluar dari gateway. Kunci agen disimpan
  sebagai hash; nilai aslinya hanya tampil sekali saat dibuat.
- **Izin tool per agen.** Daftar tool yang boleh dipakai: nama tool, `group:<layanan>`
  (search, fetch, agent, research, monitor, dataset, browser, profile, wallet) atau `*`.
  Agen hanya melihat tool yang boleh dipakainya di `tools/list`.
- **Limit request.** Per agen, per menit/jam/hari/bulan (jendela bergulir; bulan = 30
  hari), untuk semua tool, satu layanan, atau satu tool. Panggilan yang kena limit
  ditolak dengan pesan berapa lama lagi bisa dicoba, dan tidak sampai ke TinyFish.
- **Limit biaya.** Per agen dan jendela waktu, dalam USD, untuk semua tool, satu layanan
  atau satu tool. TinyFish tidak mengembalikan biaya per panggilan, jadi gateway memakai
  tabel harga (default dari halaman pricing, bisa diubah di `[harga]`):
  - Research, monitor dan dataset dihitung dari harga tetap per panggilan atau per baris.
  - Agent dan browser ditahan dari perkiraan di awal (25 step, 15 menit), lalu dikoreksi
    saat hasil `get_run` / `wait_for_run` memuat `num_of_steps`, atau daftar sesi browser
    memuat `duration_ms`.
  - Panggilan gratis (search dan fetch di Hobby, get_*, list_*) tidak pernah ditahan
    limit biaya, jadi agen tetap bisa mengecek run walau anggarannya habis.

  Angka ini perkiraan, bukan tagihan TinyFish. Cek monitor terjadwal yang berjalan
  sendiri di TinyFish tidak lewat gateway, jadi tidak ikut terhitung.
- **Log.** Setiap panggilan dicatat: waktu, agen, tool, kunci TinyFish yang menjawab,
  status (`ok`, `error`, `ditolak`), durasi, perkiraan biaya dan catatan error.

- **Dashboard.** Halaman `/dashboard` di server HTTP: kunci TinyFish (tambah manual,
  naikkan/turunkan urutan, aktif/nonaktif, hapus) dengan saldo dan status istirahatnya, kunci agen (buat, ganti, cabut, ubah izin), limit request dan biaya beserta
  pemakaiannya, log 100 panggilan terakhir per agen, dan tabel harga. Dirender di server
  tanpa JavaScript, ikut tema terang/gelap perangkat. Aktif hanya kalau
  `SEARCH_GATEWAY_ADMIN_TOKEN` diisi; masuk dengan token itu.

Setiap hasil membawa `_meta["search-gateway/akun"]`, nama kunci yang menjawab.

## Menjalankan

```bash
cargo build --release
cp gateway.example.toml gateway.toml
cp .env.example .env        # isi TINYFISH_KEY_1..3
./target/release/search-gateway status   # cek saldo tiap kunci
```

Buat kunci untuk tiap agen dan pasang limitnya:

```bash
search-gateway key create clite
search-gateway key create hermes --tools search,fetch_content,group:research
search-gateway limit set clite --per hari --max 500 --tool search
search-gateway limit set clite --per hari --max 5 --tool group:research
search-gateway limit set hermes --per menit --max 30
search-gateway limit set clite --per hari --usd 2
search-gateway limit set hermes --per bulan --usd 10 --tool group:research
search-gateway limit list
search-gateway usage
search-gateway log -n 50 --agent clite
```

Kelola kunci TinyFish (berapa pun jumlahnya):

```bash
search-gateway upstream list
search-gateway upstream add akun4             # lalu tempel kuncinya (tidak masuk riwayat shell)
search-gateway upstream add akun5 --posisi 1  # langsung jadi kunci utama
search-gateway upstream move akun4 2
search-gateway upstream disable cadangan1
search-gateway upstream enable cadangan1
search-gateway upstream rm akun5              # hanya kunci manual
```

Server yang sedang jalan membaca perubahan dari perintah ini dalam 15 detik; perubahan
dari dashboard langsung berlaku.

Perintah lain: `key list`, `key revoke <agen>`, `key rotate <agen>`,
`key tools <agen> <daftar|*>`, `limit rm <agen> --per <jendela> --tool <lingkup>`.

Dua cara agen tersambung:

- **HTTP**, satu gateway untuk banyak agen:
  `search-gateway serve` (default `127.0.0.1:8787`, endpoint `/mcp`). Agen mengirim
  kuncinya di `Authorization: Bearer sgw_...` atau `X-API-Key`. Untuk server Debian
  lewat Cloudflare Tunnel, arahkan tunnel ke `http://127.0.0.1:8787`.
- **stdio**, gateway dijalankan oleh agen di mesin yang sama:
  `search-gateway stdio --agent-key sgw_...` (atau variabel `SEARCH_GATEWAY_AGENT_KEY`).

Cara memasang di server Debian (systemd dan Cloudflare Tunnel) ada di
[docs/deploy.md](docs/deploy.md).

Opsi `--config` dan `--env-file` menunjuk file lain. Log ke stderr, atur dengan
`SEARCH_GATEWAY_LOG=debug`.

Contoh config untuk clite-rust ada di [docs/clite.md](docs/clite.md).

## Tes

```bash
cargo test
```

Tes memakai TinyFish tiruan (`tests/common/mod.rs`), tanpa kunci asli.
