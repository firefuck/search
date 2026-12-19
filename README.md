# search-gateway

Satu pintu MCP ke semua layanan [TinyFish](https://docs.tinyfish.ai) untuk agen seperti
C-lite, Hermes dan OpenClaw. Gateway tersambung ke MCP resmi TinyFish
(`https://agent.tinyfish.ai/mcp`) dan meneruskan daftar tool serta setiap panggilan.

## Yang dilakukan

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

Setiap hasil membawa `_meta["search-gateway/akun"]`, nama kunci yang menjawab.

## Menjalankan

```bash
cargo build --release
cp gateway.example.toml gateway.toml
cp .env.example .env        # isi TINYFISH_KEY_1..3 dan SEARCH_GATEWAY_TOKEN
./target/release/search-gateway status   # cek saldo tiap kunci
```

Dua cara agen tersambung:

- **HTTP**, satu gateway untuk banyak agen:
  `search-gateway serve` (default `127.0.0.1:8787`, endpoint `/mcp`). Agen mengirim
  `Authorization: Bearer <SEARCH_GATEWAY_TOKEN>` atau `X-API-Key`. Untuk server Debian
  lewat Cloudflare Tunnel, arahkan tunnel ke `http://127.0.0.1:8787`.
- **stdio**, gateway dijalankan oleh agen di mesin yang sama: `search-gateway stdio`.

Opsi `--config` dan `--env-file` menunjuk file lain. Log ke stderr, atur dengan
`SEARCH_GATEWAY_LOG=debug`.

Contoh config untuk clite-rust ada di [docs/clite.md](docs/clite.md).

## Tes

```bash
cargo test
```

Tes memakai TinyFish tiruan (`tests/common/mod.rs`), tanpa kunci asli.
