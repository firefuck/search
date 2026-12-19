# Menyambungkan clite-rust

Buat dulu kunci agen untuk C-lite: `search-gateway key create clite`. Simpan kuncinya
di lingkungan C-lite sebagai `SEARCH_GATEWAY_KEY`.

Tambahkan salah satu blok ini ke `mcp_servers` di config clite-rust
(lihat `docs/konfigurasi.md` di repo clite). Tool gateway muncul di C-lite sebagai
`mcp_tinyfish_<tool>`, misalnya `mcp_tinyfish_search`.

## Lewat HTTP (gateway di server)

```yaml
mcp_servers:
  tinyfish:
    url: https://tinyfish.domain-bos.com/mcp
    headers: {Authorization: "Bearer ${SEARCH_GATEWAY_KEY}"}
    timeout: 600
```

Ganti alamatnya dengan hostname Cloudflare Tunnel yang mengarah ke
`http://127.0.0.1:8787`. Untuk gateway di mesin yang sama, pakai
`http://127.0.0.1:8787/mcp`.

## Lewat stdio (gateway di mesin yang sama dengan C-lite)

```yaml
mcp_servers:
  tinyfish:
    command: /opt/search-gateway/search-gateway
    args: ["--config", "/opt/search-gateway/gateway.toml", "--env-file", "/opt/search-gateway/.env", "stdio"]
    env: {SEARCH_GATEWAY_AGENT_KEY: "${SEARCH_GATEWAY_KEY}"}
    timeout: 600
```

Pastikan `storage.path` di `gateway.toml` adalah path absolut, karena C-lite menjalankan
gateway dari folder kerjanya sendiri.

Uji dengan `clite-rust mcp test tinyfish`.
