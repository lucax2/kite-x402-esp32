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

在本仓库中将 `config.example` 复制为 `config.local`，填写 WPA2 Wi-Fi 凭据及付款配置：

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

如果检测到多个串口，为 `espflash flash` 增加 `--port <PORT>`，选择开发板的原生 USB Serial/JTAG 端口。`Kite Testnet wallet:` 后面是设备钱包的公开地址；串口也会打印匹配的报价和付款结果。

## 3. 自动付款流程

设备联网并同步时间后，先向 `KITE_API_URL` 发一次不带付款的 GET。如果 API 直接返回成功，就不付款。如果返回 `402`，设备只接受目标 URL、Kite Testnet、pieUSD、收款地址和单笔限额都符合配置的报价，在发送前，先将报价金额持久化计入 NVS 的累计预算；只有预留成功才会向**同一个 HTTPS URL**发送一次带 `PAYMENT-SIGNATURE` 的 GET。无需串口连接或人工确认。

测试时只给串口显示的设备地址转入少量 **Kite Testnet pieUSD**，再重启设备。这是独立设备钱包，不读取 Kite Passport 钱包，也不使用原生 KITE 付款。

**重启、重新上电或刷写后启动都可能产生新的一笔付款，但持久化累计预算会限制总预留额。** 签名请求发送前就会提交预算预留；即使断电或付款结果不确定，也不会自动退还。这是以降低超额付款风险为先的保守策略。结果不确定时，请用串口上的付款地址和 nonce 对账。正常刷写不需要擦除 NVS。擦除 NVS 会重置预算，但也会丢失设备钱包；不要把擦除 NVS 当作日常重置预算的方法。`KITE_BUDGET_ATOMIC` 是设备生命周期累计上限，不是每日额度；未启用 NVS 加密时，该预算状态也未受加密保护。

**仅用于测试：** 当前示例未启用 Flash/NVS 加密；能读取设备 Flash 的人可能获取签名私钥。擦除或损坏 NVS 也可能丢失钱包。Wi-Fi 凭据编译进固件，`config.local` 已被 Git 忽略；不要分享包含真实凭据的固件，也不要存放有价值的资金。

## 主机端测试

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

测试不需要设备、网络或资金。模拟 transport 覆盖自动付款、拒绝不合规报价、回执和付款失败分支；签名逐字节对比 Foundry `cast wallet sign --data` 生成的 [EIP-712 测试向量](tests/fixtures/eip712.json)。主机测试不代替真机 Wi-Fi、串口和链上测试。
