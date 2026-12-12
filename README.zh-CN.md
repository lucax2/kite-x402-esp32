# Kite x402 on ESP32-S3

[English](README.md) · 简体中文

本文是英文 README 的翻译。如有差异，以[英文版](README.md)为准。

一个基于 Rust 和 ESP-IDF 的 Kite 测试网 x402 付款客户端。ESP32-S3 收到符合配置的 HTTP 402 报价后，自动签署 EIP-712 `TransferWithAuthorization`，由收款服务通过 facilitator 完成结算。服务端可使用 [kite-x402-axum](https://github.com/lucax2/kite-x402-axum)。

**仅在测试网上自动付款。** 在持久化累计预算耗尽前，每次启动都可能发起一笔付款；请只向设备钱包转入少量测试币。

| 项目 | 支持范围 |
| --- | --- |
| 芯片 | ESP32-S3，至少 4 MB Flash，使用原生 USB Serial/JTAG 串口 |
| x402 | v2，`exact` / EIP-3009，只发送 GET |
| 网络 | Kite Testnet (`eip155:2368`)，不支持主网 |
| 付款模式 | 每次启动处理一次请求，无需人工确认；累计付款预留额持久保存在 NVS |
| 代币 | `pieUSD` (`0x38129cf4CE5E183eFF248F42A7D345Bb1B47621A`)，18 位精度；EIP-712 域为 `pieUSD` / `1` |
| 钱包 | Wi-Fi 启动后通过硬件 RNG 在设备上生成，密钥写入 NVS，重启后继续使用；串口只输出公开地址 |

## 1. 准备 x402 服务

已有兼容的 HTTPS 端点可以跳过这一步。例如用 `kite-x402-axum` 搭建一个测试网天气 API：

```sh
# 在 kite-x402-axum 仓库执行；替换成你控制的 Kite Testnet 收款地址。
KITE_NETWORK=testnet \
PAY_TO=0xYOUR_MERCHANT_ADDRESS \
PRICE_USD=0.001 \
UPSTREAM_URL=https://api.open-meteo.com \
cargo run --locked -p kite-x402-service
```

服务默认在 `8402` 端口监听。在它前面部署 TLS 反向代理，并使用 ESP-IDF CA bundle 信任的证书。反代必须保留外部 `Host`、设置 `X-Forwarded-Proto: https`，转发 `PAYMENT-*` 请求/响应头，并且不要缓存或自动重试付费请求。这样服务发布的 `resource.url` 才会与 ESP32 的配置匹配。可以先用未签名 GET 确认端点返回 `402` 及 `PAYMENT-REQUIRED`：

```sh
curl -i 'https://kite-demo.example.com/v1/forecast?latitude=22.32&longitude=114.17&current=temperature_2m'
```

## 2. 编译与刷写

先安装好 Rust/rustup、Git、Python 和 ESP-IDF 的系统构建依赖，再安装 Espressif 工具链：

```sh
cargo install espup --locked
cargo install ldproxy --locked
cargo install espflash --locked
espup install --std --targets esp32s3
. "$HOME/export-esp.sh"
```

在本仓库中将 `config.example` 复制为 `config.local`，填写付款配置。Wi-Fi 凭据会在设备首次启动时输入：

| 变量 | 配置值 |
| --- | --- |
| `KITE_API_URL` | 收费 API 的完整 HTTPS URL，包括查询参数（如果有）。不是 facilitator 的地址。 |
| `KITE_PAY_TO` | 商家的 Kite 测试网收款地址。自建服务时应与服务端的 `PAY_TO` 一致。不是设备钱包地址。 |
| `KITE_MAX_ATOMIC` | 单笔付款上限，以 pieUSD 最小单位填写。例如 `0.001 pieUSD` 对应 `1000000000000000`。 |
| `KITE_BUDGET_ATOMIC` | 持久化累计预留额上限，以 pieUSD 最小单位填写；跨重启和固件更新保存在 NVS。请谨慎设置，且不得低于单笔上限。 |

```sh
cp config.example config.local
# 加载配置前先编辑 config.local。
. ./config.local
cargo +esp firmware --locked
espflash flash --monitor --partition-table partitions.csv \
  --bootloader target/xtensa-esp32s3-espidf/release/bootloader.bin \
  target/xtensa-esp32s3-espidf/release/kite-x402-esp32
```

首次启动时保持 `--monitor` 连接。设备会通过 USB Serial/JTAG 提示输入 Wi-Fi SSID 和密码，将其保存在 NVS，后续启动会复用。每项单独输入一行。串口终端可能会回显输入内容，请使用私密且不录制的终端会话，并在配置完成后关闭。如果连接失败，设备会清除已保存的 Wi-Fi 凭据；重新启动并连接 monitor 后即可再次配置。`Kite Testnet wallet:` 后面是设备钱包的公开地址；串口也会打印匹配的报价和付款结果。

## 3. 生产安全配置（ESP32-S3）

默认的 `sdkconfig.defaults` 用于开发。`sdkconfig.defaults.production` 生产配置启用 Secure Boot V2、Flash Encryption Release 模式和 NVS 加密；`partitions.production.csv` 添加了 ESP-IDF 所需的加密 `nvs_keys` 分区。生产配置使用独立生成的 `sdkconfig`，避免意外沿用开发构建设置。

构建前，请在受控环境生成 Secure Boot V2 RSA 签名密钥。默认密钥文件已加入 Git 忽略规则：

```sh
. ./config.local
espsecure.py generate_signing_key secure_boot_signing_key.pem
ESP_IDF_SDKCONFIG=sdkconfig.production \
ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.defaults.production" \
cargo +esp firmware --locked
```

将 `secure_boot_signing_key.pem` 离线保存在经过加密、访问受控的备份中。它是固件签名权限：持有该密钥的人可以制作被已配置设备接受的固件。不要将它提交到版本控制、放进固件镜像或普通构建产物。丢失它可能导致设备无法再更新为新签名固件。设备配置前应先备份并验证备份可读。

设备配置前检查 `sdkconfig.production`，确认以下项目均为 `=y`：`CONFIG_SECURE_BOOT`、`CONFIG_SECURE_BOOT_V2_ENABLED`、`CONFIG_SECURE_BOOT_BUILD_SIGNED_BINARIES`、`CONFIG_SECURE_FLASH_ENC_ENABLED`、`CONFIG_SECURE_FLASH_ENCRYPTION_MODE_RELEASE`、`CONFIG_NVS_ENCRYPTION` 和 `CONFIG_NVS_SEC_KEY_PROTECT_USING_FLASH_ENC`。确认分区表文件是 `partitions.production.csv`，且构建出的分区表在 `0xf000` 包含 `nvs_keys`。生成配置不符时请停止。每次新的生产配置构建都使用干净的生产 `sdkconfig`，不要复用开发配置。

**生产首次启动会不可逆地烧写 eFuse。** Secure Boot 和 Flash Encryption 由 bootloader 在首次启动时启用；Release 模式会限制 ROM 下载模式的 Flash 操作。首次启动前，按 Espressif ESP-IDF v5.4.2 ESP32-S3 官方流程完整阅读 [Secure Boot V2](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/security/secure-boot-v2.html)、[Flash Encryption](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/security/flash-encryption.html) 和 [NVS Encryption](https://docs.espressif.com/projects/esp-idf/en/v5.4.2/esp32s3/api-reference/storage/nvs_encryption.html)。先用可丢弃开发板演练完整流程。锁定生产设备前，准备好已签名的恢复/更新固件及签名密钥。本仓库只提供配置，不会替你烧写 eFuse 或配置设备。

### 设备钱包恢复与轮换

钱包私钥在设备上生成，只保存在 NVS。当前固件没有钱包导出、备份、恢复或密钥轮换命令。Wi-Fi 连接失败后可以重新配置凭据，这不会擦除钱包或付款预算。已配置设备上的 Flash/NVS 加密只能保护静态数据，不能提供可恢复备份。请将设备钱包视为一次性钱包，只保留少量余额。设备丢失或损坏时，应假定私钥和资金无法找回。若设备仍可工作且要弃用钱包，应先通过单独审计过的恢复流程转出余额；不要通过擦除 NVS 或重新生成密钥来直接轮换。正式部署多台设备前，应先完成经过审查的恢复/轮换工具及逐设备密钥托管流程。

## 4. 自动付款流程

设备联网并同步时间后，先向 `KITE_API_URL` 发一次不带付款的 GET。如果 API 直接返回成功，就不付款。如果返回 `402`，设备只接受目标 URL、Kite Testnet、pieUSD、收款地址和单笔限额都符合配置的报价，在发送前，先将报价金额持久化计入 NVS 的累计预算；只有预留成功才会向**同一个 HTTPS URL**发送一次带 `PAYMENT-SIGNATURE` 的 GET。无需串口连接或人工确认。

测试时只给串口显示的设备地址转入少量 **Kite Testnet pieUSD**，再重启设备。这是独立设备钱包，不读取 Kite Passport 钱包，也不使用原生 KITE 付款。

**重启、重新上电或刷写后启动都可能产生新的一笔付款，但持久化累计预算会限制总预留额。** 签名请求发送前就会提交预算预留；即使断电或付款结果不确定，也不会自动退还。这是以降低超额付款风险为先的保守策略。结果不确定时，请用串口上的付款地址和 nonce 对账。正常刷写不需要擦除 NVS。擦除 NVS 会重置预算，但也会丢失设备钱包；不要把擦除 NVS 当作日常重置预算的方法。`KITE_BUDGET_ATOMIC` 是设备生命周期累计上限，不是每日额度；未启用 NVS 加密时，该预算状态也未受加密保护。

**开发配置提示：** 默认构建未启用 Secure Boot、Flash Encryption 或 NVS Encryption。不要在开发配置中使用敏感 Wi-Fi 凭据或有价值的资金；已配置生产设备请使用生产档。Wi-Fi 密码在运行时输入，不包含在固件镜像中；生产档会将它保存在加密 NVS，开发档则以未加密形式保存。收费端点和付款限额仍会编译进固件。构建日志、串口日志、终端录制、固件产物和备份都可能泄露付款配置或运行信息，请妥善保管。

## 主机端测试

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

测试不需要设备、网络或资金。模拟 transport 覆盖自动付款、拒绝不合规报价、回执和付款失败分支；签名逐字节对比 Foundry `cast wallet sign --data` 生成的 [EIP-712 测试向量](tests/fixtures/eip712.json)。主机测试不代替真机 Wi-Fi、串口和链上测试。
