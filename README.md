# Kite x402 on ESP32-S3

English · [简体中文](README.zh-CN.md)

This English README is the source of truth. If the translations differ, follow this version.

A Rust and ESP-IDF x402 payment client for Kite Testnet. When the ESP32-S3 receives an HTTP 402 quote that matches its configuration, it automatically signs an EIP-712 `TransferWithAuthorization`. The merchant API settles the payment through a facilitator. You can use [kite-x402-axum](https://github.com/lucax2/kite-x402-axum) as the merchant API.

**Payments are automatic and testnet-only.** Each boot can trigger a payment until the persistent cumulative budget is exhausted. Only fund the device with a small amount of testnet tokens.

| Item | Supported configuration |
| --- | --- |
| Hardware | ESP32-S3 with at least 4 MB of flash and native USB Serial/JTAG |
| x402 | v2, `exact` / EIP-3009, GET only |
| Network | Kite Testnet (`eip155:2368`); mainnet is not supported |
| Payment behavior | One request flow per boot, no manual confirmation; persistent cumulative spend reservation |
| Token | `pieUSD` (`0x38129cf4CE5E183eFF248F42A7D345Bb1B47621A`), 18 decimals; EIP-712 domain name `pieUSD`, version `1` |
| Wallet | Generated on the device using the hardware RNG after Wi-Fi starts. The key is stored in NVS and reused on later boots; the serial console prints only the public address. |

## 1. Set up an x402 service

Skip this step if you already have a compatible HTTPS endpoint. To create a testnet weather endpoint with `kite-x402-axum`, run:

```sh
# Run in the kite-x402-axum repository. Use a Kite Testnet receiving address you control.
KITE_NETWORK=testnet \
PAY_TO=0xYOUR_MERCHANT_ADDRESS \
PRICE_USD=0.001 \
UPSTREAM_URL=https://api.open-meteo.com \
cargo run --locked -p kite-x402-service
```

The service listens on port `8402` by default. Put it behind a TLS reverse proxy with a certificate trusted by the ESP-IDF CA bundle. Preserve the public `Host`, set `X-Forwarded-Proto: https`, and forward `PAYMENT-*` request and response headers. Do not cache or automatically retry paid requests. The `resource.url` advertised by the service must match the endpoint configured on the ESP32.

Use an unsigned GET to check that the endpoint returns `402` and a `PAYMENT-REQUIRED` header:

```sh
curl -i 'https://kite-demo.example.com/v1/forecast?latitude=22.32&longitude=114.17&current=temperature_2m'
```

## 2. Build and flash

Install Rust and `rustup`, Git, Python, and the ESP-IDF system build dependencies. Then install the Espressif toolchain and flash utility:

```sh
cargo install espup --locked
cargo install ldproxy --locked
cargo install espflash --locked
espup install --std --targets esp32s3
. "$HOME/export-esp.sh"
```

In this repository, copy `config.example` to `config.local` and fill in the WPA2 Wi-Fi credentials and payment settings:

| Variable | Value |
| --- | --- |
| `KITE_API_URL` | Full HTTPS URL of the paid API, including any query string. This is not the facilitator URL. |
| `KITE_PAY_TO` | Merchant's Kite Testnet receiving address. If you run the service, use the same address as its `PAY_TO`. This is not the device wallet address. |
| `KITE_MAX_ATOMIC` | Maximum amount per payment in atomic pieUSD units. For example, `0.001 pieUSD` is `1000000000000000`. |
| `KITE_BUDGET_ATOMIC` | Lifetime cumulative reservation cap in atomic pieUSD units, stored in NVS across reboots and firmware updates. Choose it intentionally; it must be at least the per-payment cap. |

```sh
cp config.example config.local
# Edit config.local before sourcing it.
. ./config.local
cargo +esp firmware --locked
espflash flash --monitor --partition-table partitions.csv \
  --bootloader target/xtensa-esp32s3-espidf/release/bootloader.bin \
  target/xtensa-esp32s3-espidf/release/kite-x402-esp32
```

If more than one serial port is detected, pass `--port <PORT>` to `espflash flash` and select the board's native USB Serial/JTAG port. The console prints the device's public address after `Kite Testnet wallet:` and logs any matching quote and payment result.

## 3. Automatic payment flow

After connecting to Wi-Fi and synchronizing its clock, the device sends an unsigned GET to `KITE_API_URL`. If the API returns a successful response, the device does not pay. If the API returns `402`, the device checks that the quote matches the configured URL, Kite Testnet, pieUSD, the merchant address, and the per-payment cap. Immediately before sending, it durably reserves the quote against the lifetime cumulative budget in NVS. Only if that reservation succeeds does it send one GET with `PAYMENT-SIGNATURE` to the **same HTTPS URL**. No serial connection or manual confirmation is needed.

To test a payment, send a small amount of **Kite Testnet pieUSD** to the device address shown on the serial console, then reboot the device. Payments use pieUSD from the device wallet, not a Kite Passport wallet or native KITE tokens.

**Rebooting, power cycling, or booting after flashing may trigger another payment, but the persistent cumulative budget limits total reservations.** A reservation is committed before the signed request; it is never automatically refunded, including if power is lost or the result is uncertain. This intentionally favors preventing overspend over availability. Reconcile uncertain payments using the payer address and nonce from the console. Normal flashing does not require erasing NVS. Erasing NVS resets the budget but also loses the device wallet; do not erase it as a routine budget reset. `KITE_BUDGET_ATOMIC` is a lifetime cap, not a daily allowance, and is not cryptographically protected unless NVS encryption is enabled.

**For testing only:** Flash and NVS encryption are not enabled. Anyone who can read the device's flash may be able to extract the signing key. Erasing or corrupting NVS may also cause wallet loss. Wi-Fi credentials are compiled into the firmware. `config.local` is ignored by Git; do not share firmware built with real credentials or store valuable funds in the device wallet.

## Host tests

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The tests require no device, network, or funds. A mock HTTP transport covers automatic payment, rejected quotes, receipts, and failure paths. The signature is checked byte for byte against an [EIP-712 test vector](tests/fixtures/eip712.json) generated with Foundry's `cast wallet sign --data`. Host tests do not replace on-device Wi-Fi, serial, or on-chain testing.
