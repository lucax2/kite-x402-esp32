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

In this repository, copy `config.example` to `config.local` and fill in the payment settings. Wi-Fi credentials are provisioned on the device at first boot:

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

Keep `--monitor` attached on first boot. The device prompts for the Wi-Fi SSID and password over USB Serial/JTAG, stores them in NVS, and reuses them on later boots. Type each value on its own line. The serial terminal may echo input, so use a private, non-recording terminal session and close it after setup. If connection fails, the device clears the saved Wi-Fi credentials; reboot with the monitor attached to provision again. The console prints the device's public address after `Kite Testnet wallet:` and logs any matching quote and payment result.

## 3. Production security profile (ESP32-S3)

The default `sdkconfig.defaults` is for development. The production profile in `sdkconfig.defaults.production` enables Secure Boot V2, Flash Encryption Release mode, and NVS encryption. `partitions.production.csv` adds the encrypted `nvs_keys` partition required by ESP-IDF. The production profile is separate so its generated `sdkconfig` cannot silently inherit a development build's choices.

Before building, generate the Secure Boot V2 RSA signing key in a controlled environment. The default key path is ignored by Git:

```sh
. ./config.local
espsecure.py generate_signing_key secure_boot_signing_key.pem
ESP_IDF_SDKCONFIG=sdkconfig.production \
ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.defaults.production" \
cargo +esp firmware --locked
```

Keep `secure_boot_signing_key.pem` offline in encrypted, access-controlled backups. It is the firmware signing authority: anyone with it can produce firmware accepted by devices provisioned with its public digest. Do not put it in source control, the firmware image, or ordinary build artifacts. Losing it can permanently prevent future signed firmware updates. Back up the generated key and verify the backup before provisioning devices.

Before any device provisioning, inspect `sdkconfig.production` and confirm these are all `=y`: `CONFIG_SECURE_BOOT`, `CONFIG_SECURE_BOOT_V2_ENABLED`, `CONFIG_SECURE_BOOT_BUILD_SIGNED_BINARIES`, `CONFIG_SECURE_FLASH_ENC_ENABLED`, `CONFIG_SECURE_FLASH_ENCRYPTION_MODE_RELEASE`, `CONFIG_NVS_ENCRYPTION`, and `CONFIG_NVS_SEC_KEY_PROTECT_USING_FLASH_ENC`. Confirm it names `partitions.production.csv` and that the built partition table contains `nvs_keys` at `0xf000`. Stop if the generated config does not match. A clean production sdkconfig is used for each new provisioning build; do not reuse a development `sdkconfig`.

**Provisioning changes eFuses irreversibly.** Secure Boot and Flash Encryption take effect through the bootloader on first boot. Release mode restricts ROM download-mode flash operations. Follow Espressif's ESP-IDF v5.4.2 ESP32-S3 [Secure Boot V2](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/security/secure-boot-v2.html), [Flash Encryption](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/security/flash-encryption.html), and [NVS Encryption](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/api-reference/storage/nvs_encryption.html) provisioning workflows before first boot. Test the complete process on a disposable board first. Keep signed recovery/update artifacts and the signing key available before locking production devices. This repository provides the profile; it does not burn eFuses or provision devices for you.

### Device wallet recovery and rotation

The wallet private key is generated on the device and stored only in NVS. The firmware currently has no wallet export, backup, restore, or key-rotation command. Wi-Fi credentials can be reprovisioned after a connection failure; this does not erase the wallet or payment budget. Flash/NVS encryption protects data at rest on a provisioned device; it does not create a recoverable backup. Treat the wallet as disposable and keep only a small balance. If a device is lost or destroyed, assume its wallet key and funds cannot be recovered. If a device is still working and its wallet must be retired, first transfer remaining tokens using a separately audited recovery process; do not erase NVS or generate a new key as a rotation shortcut. Fleet deployment should wait for a reviewed recovery/rotation tool and documented per-device key custody.

## 4. Automatic payment flow

After connecting to Wi-Fi and synchronizing its clock, the device sends an unsigned GET to `KITE_API_URL`. If the API returns a successful response, the device does not pay. If the API returns `402`, the device checks that the quote matches the configured URL, Kite Testnet, pieUSD, the merchant address, and the per-payment cap. Immediately before sending, it durably reserves the quote against the lifetime cumulative budget in NVS. Only if that reservation succeeds does it send one GET with `PAYMENT-SIGNATURE` to the **same HTTPS URL**. No serial connection or manual confirmation is needed.

To test a payment, send a small amount of **Kite Testnet pieUSD** to the device address shown on the serial console, then reboot the device. Payments use pieUSD from the device wallet, not a Kite Passport wallet or native KITE tokens.

**Rebooting, power cycling, or booting after flashing may trigger another payment, but the persistent cumulative budget limits total reservations.** A reservation is committed before the signed request; it is never automatically refunded, including if power is lost or the result is uncertain. This intentionally favors preventing overspend over availability. Reconcile uncertain payments using the payer address and nonce from the console. Normal flashing does not require erasing NVS. Erasing NVS resets the budget but also loses the device wallet; do not erase it as a routine budget reset. `KITE_BUDGET_ATOMIC` is a lifetime cap, not a daily allowance, and is not cryptographically protected unless NVS encryption is enabled.

**Development profile warning:** The default build does not enable Secure Boot, Flash Encryption, or NVS Encryption. Do not use it with sensitive Wi-Fi credentials or valuable funds. Use the production profile for provisioned hardware. The Wi-Fi password is entered at runtime and is not part of the firmware image. In the production profile it is stored in encrypted NVS; the development profile stores it unencrypted. The payment endpoint and payment limits are still compiled into the firmware. Build logs, serial logs, terminal recordings, firmware artifacts, and backups may expose payment configuration or operational data; keep them private.

## Host tests

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The tests require no device, network, or funds. A mock HTTP transport covers automatic payment, rejected quotes, receipts, and failure paths. The signature is checked byte for byte against an [EIP-712 test vector](tests/fixtures/eip712.json) generated with Foundry's `cast wallet sign --data`. Host tests do not replace on-device Wi-Fi, serial, or on-chain testing.
