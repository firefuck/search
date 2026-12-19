# Memasang di server Debian

## 1. Build dan salin

```bash
cargo build --release
sudo mkdir -p /opt/search-gateway
sudo cp target/release/search-gateway gateway.example.toml .env.example /opt/search-gateway/
cd /opt/search-gateway
sudo cp gateway.example.toml gateway.toml
sudo cp .env.example .env && sudo chmod 600 .env   # isi kunci TinyFish dan token admin
```

Di `gateway.toml`, isi `storage.path = "/opt/search-gateway/gateway.db"` dan biarkan
`server.listen = "127.0.0.1:8787"`, supaya gateway hanya bisa dicapai lewat tunnel.

## 2. Layanan systemd

`/etc/systemd/system/search-gateway.service`:

```ini
[Unit]
Description=search-gateway (MCP TinyFish)
After=network-online.target
Wants=network-online.target

[Service]
WorkingDirectory=/opt/search-gateway
ExecStart=/opt/search-gateway/search-gateway --config gateway.toml --env-file .env serve
Restart=on-failure
User=search-gateway
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=/opt/search-gateway

[Install]
WantedBy=multi-user.target
```

```bash
sudo useradd --system --no-create-home search-gateway
sudo chown -R search-gateway: /opt/search-gateway
sudo systemctl daemon-reload && sudo systemctl enable --now search-gateway
journalctl -u search-gateway -f
```

## 3. Cloudflare Tunnel

Tambahkan hostname di config tunnel yang sudah ada:

```yaml
ingress:
  - hostname: tinyfish.domain-bos.com
    service: http://127.0.0.1:8787
```

Endpoint MCP untuk agen: `https://tinyfish.domain-bos.com/mcp`.
Dashboard: `https://tinyfish.domain-bos.com/dashboard`. Kalau ingin lapisan kedua,
pasang Cloudflare Access untuk path `/dashboard*` saja, karena agen tidak bisa
melewati halaman masuk Access di `/mcp`.

## 4. Kunci TinyFish tambahan

```bash
sudo -u search-gateway ./search-gateway upstream add akun4   # tempel kuncinya
sudo -u search-gateway ./search-gateway upstream list
```

Atau lewat bagian Akun TinyFish di dashboard. Kunci manual tersimpan di
`gateway.db`, jadi cadangkan dan jaga file itu seperti `.env`.

## 5. Kunci agen

```bash
cd /opt/search-gateway
sudo -u search-gateway ./search-gateway key create clite
sudo -u search-gateway ./search-gateway limit set clite --per hari --usd 2
```

Atau buat lewat dashboard.
