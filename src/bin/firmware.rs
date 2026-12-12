#[cfg(not(target_os = "espidf"))]
fn main() {
    eprintln!("Firmware requires an ESP32-S3 target; see README.md. Run `cargo test` on the host.");
}

#[cfg(target_os = "espidf")]
fn main() {
    esp_idf_svc::sys::link_patches();
    if let Err(error) = device::run() {
        eprintln!("Stopped: {error}");
    }
}

#[cfg(target_os = "espidf")]
mod device {
    use std::io::{self, Write};
    use std::thread::sleep;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use embedded_svc::http::{client::Client, Method};
    use esp_idf_svc::eventloop::EspSystemEventLoop;
    use esp_idf_svc::hal::peripherals::Peripherals;
    use esp_idf_svc::http::client::{
        Configuration as HttpConfiguration, EspHttpConnection, FollowRedirectsPolicy,
    };
    use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
    use esp_idf_svc::sntp::{EspSntp, SyncStatus};
    use esp_idf_svc::wifi::{
        AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi,
    };
    use kite_x402_esp32::{
        get_once, Outcome, Policy, Quote, Response, Wallet, MAX_HEADER_LEN, PAYMENT_REQUIRED,
        PAYMENT_RESPONSE, PAYMENT_SIGNATURE,
    };
    use zeroize::Zeroizing;

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
    const KEY: &str = "testnet-key";
    const WIFI_SSID_KEY: &str = "wifi-ssid";
    const WIFI_PASSWORD_KEY: &str = "wifi-password";
    const BUDGET_A: &str = "budget-a";
    const BUDGET_B: &str = "budget-b";
    const BODY_PREVIEW_LEN: usize = 2048;

    pub fn run() -> Result<()> {
        let partition = EspDefaultNvsPartition::take_with(false)?;
        let max_atomic =
            option_env!("KITE_MAX_ATOMIC").ok_or("set KITE_MAX_ATOMIC at build time")?;
        let max_payment = parse_positive_atomic(max_atomic)
            .ok_or("KITE_MAX_ATOMIC must be a positive integer")?;
        let budget_cap = parse_positive_atomic(
            option_env!("KITE_BUDGET_ATOMIC").ok_or("set KITE_BUDGET_ATOMIC at build time")?,
        )
        .filter(|cap| *cap >= max_payment)
        .ok_or("KITE_BUDGET_ATOMIC must be a positive integer no smaller than KITE_MAX_ATOMIC")?;
        let policy = Policy::new(
            option_env!("KITE_API_URL").ok_or("set KITE_API_URL at build time")?,
            option_env!("KITE_PAY_TO").ok_or("set KITE_PAY_TO at build time")?,
            max_atomic,
        )?;
        // The production profile encrypts this default NVS partition. Credentials are
        // provisioned through the USB serial console instead of being compiled in.
        let mut nvs = EspDefaultNvs::new(partition.clone(), "kite-wallet", true)?;
        let (ssid, password) = load_or_provision_wifi(&mut nvs)?;
        let peripherals = Peripherals::take()?;
        let events = EspSystemEventLoop::take()?;
        let mut wifi = BlockingWifi::wrap(
            EspWifi::new(peripherals.modem, events.clone(), Some(partition.clone()))?,
            events,
        )?;
        wifi.set_configuration(&Configuration::Client(ClientConfiguration {
            ssid: ssid.as_str().try_into().map_err(|_| "invalid Wi-Fi SSID")?,
            password: password
                .as_str()
                .try_into()
                .map_err(|_| "invalid Wi-Fi password")?,
            auth_method: AuthMethod::WPA2Personal,
            ..Default::default()
        }))?;
        wifi.start()?;
        if let Err(error) = wifi.connect() {
            nvs.remove(WIFI_SSID_KEY)?;
            nvs.remove(WIFI_PASSWORD_KEY)?;
            return Err(format!(
                "Wi-Fi connection failed; saved credentials cleared. Reboot with the USB serial monitor open to provision again: {error}"
            ).into());
        }
        if let Err(error) = wifi.wait_netif_up() {
            nvs.remove(WIFI_SSID_KEY)?;
            nvs.remove(WIFI_PASSWORD_KEY)?;
            return Err(format!(
                "Wi-Fi did not become available; saved credentials cleared. Reboot with the USB serial monitor open to provision again: {error}"
            ).into());
        }

        // ESP32-S3's hardware RNG has its continuous RF entropy source while Wi-Fi is enabled.
        let wallet = load_or_create_wallet(&mut nvs)?;
        println!("Kite Testnet wallet: {}", wallet.address());

        let sntp = EspSntp::new_default()?;
        let started = Instant::now();
        while sntp.get_sync_status() != SyncStatus::Completed {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err("SNTP sync timed out; no HTTP request sent".into());
            }
            sleep(Duration::from_millis(200));
        }

        let outcome = get_once(
            &policy,
            &wallet,
            https_get,
            print_quote,
            || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|t| t.as_secs())
            },
            || {
                let mut nonce = [0; 32];
                getrandom::getrandom(&mut nonce).ok()?;
                Some(nonce)
            },
            |amount| match reserve_budget(&mut nvs, amount, budget_cap) {
                Ok(true) => true,
                Ok(false) => {
                    println!("Cumulative pieUSD budget exhausted; no signed GET sent.");
                    false
                }
                Err(error) => {
                    println!(
                        "Could not durably reserve payment budget; no signed GET sent: {error}"
                    );
                    false
                }
            },
            |nonce| println!("Submitting one signed GET. EIP-3009 nonce: {nonce}"),
        )?;
        match outcome {
            Outcome::Free { status, body } => {
                println!("Unpaid HTTP {status}. Response preview: {body:?}")
            }
            Outcome::Paid {
                transaction,
                status,
                body,
                ..
            } => {
                println!("Server reported settlement: {transaction}");
                println!("HTTP {status}. Response preview: {body:?}");
            }
            Outcome::Uncertain { nonce, reason } => {
                println!(
                    "Payment outcome unknown ({reason}). Reconcile nonce {nonce} before rebooting."
                );
            }
        }
        Ok(())
    }

    fn load_or_provision_wifi(nvs: &mut EspDefaultNvs) -> Result<(String, String)> {
        let mut ssid_buf = Zeroizing::new([0u8; 32]);
        let mut password_buf = Zeroizing::new([0u8; 64]);
        let stored_ssid = nvs.get_blob(WIFI_SSID_KEY, &mut ssid_buf[..])?;
        let stored_password = nvs.get_blob(WIFI_PASSWORD_KEY, &mut password_buf[..])?;
        match (stored_ssid, stored_password) {
            (Some(ssid), Some(password)) => {
                let ssid = std::str::from_utf8(ssid)?.to_owned();
                let password = std::str::from_utf8(password)?.to_owned();
                validate_wifi(&ssid, &password)?;
                println!("Using Wi-Fi credentials stored in NVS.");
                Ok((ssid, password))
            }
            (None, None) => provision_wifi(nvs),
            _ => {
                // Recover from power loss between the two NVS writes without erasing
                // the wallet or cumulative payment budget in the same namespace.
                nvs.remove(WIFI_SSID_KEY)?;
                nvs.remove(WIFI_PASSWORD_KEY)?;
                println!("Incomplete Wi-Fi setup was cleared; enter credentials again.");
                provision_wifi(nvs)
            }
        }
    }

    fn provision_wifi(nvs: &mut EspDefaultNvs) -> Result<(String, String)> {
        println!("First-time Wi-Fi setup over USB serial.");
        println!("Enter credentials in a private, non-recording serial terminal.");
        let ssid = read_console_line("Wi-Fi SSID: ")?;
        let password = read_console_line("Wi-Fi password: ")?;
        validate_wifi(&ssid, &password)?;
        nvs.set_blob(WIFI_SSID_KEY, ssid.as_bytes())?;
        nvs.set_blob(WIFI_PASSWORD_KEY, password.as_bytes())?;
        println!("Wi-Fi credentials saved in NVS.");
        Ok((ssid, password))
    }

    fn read_console_line(prompt: &str) -> Result<String> {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let value = input.trim_end_matches(['\r', '\n']).to_owned();
        if value.chars().any(|ch| ch == '\r' || ch == '\n') {
            return Err("Wi-Fi credential must fit on one line".into());
        }
        Ok(value)
    }

    fn validate_wifi(ssid: &str, password: &str) -> Result<()> {
        if ssid.is_empty() || ssid.len() > 32 || ssid.chars().any(char::is_control) {
            return Err("Wi-Fi SSID must be 1-32 UTF-8 bytes".into());
        }
        let valid_password = (8..=63).contains(&password.len())
            || (password.len() == 64 && password.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if !valid_password || password.chars().any(char::is_control) {
            return Err("Wi-Fi password must be 8-63 bytes or 64 hexadecimal characters".into());
        }
        Ok(())
    }

    // Record layout: generation (u64 LE), cumulative reserved amount (u128 LE),
    // CRC32 of the first 24 bytes (u32 LE). Alternating slots preserve the previous
    // committed record if power is lost while NVS replaces the inactive slot.
    fn read_budget_slot(nvs: &EspDefaultNvs, key: &str) -> Result<Option<(u64, u128)>> {
        let mut bytes = [0u8; 28];
        let Some(blob) = nvs.get_blob(key, &mut bytes)? else {
            return Ok(None);
        };
        if blob.len() != bytes.len()
            || crc32(&bytes[..24]) != u32::from_le_bytes(bytes[24..28].try_into()?)
        {
            return Err(
                format!("invalid cumulative budget record in {key}; refusing payment").into(),
            );
        }
        let generation = u64::from_le_bytes(bytes[..8].try_into()?);
        let amount = u128::from_le_bytes(bytes[8..24].try_into()?);
        if generation == 0 {
            return Err(format!("invalid cumulative budget generation in {key}").into());
        }
        Ok(Some((generation, amount)))
    }

    fn reserve_budget(nvs: &mut EspDefaultNvs, amount: u128, cap: u128) -> Result<bool> {
        let a = read_budget_slot(nvs, BUDGET_A)?;
        let b = read_budget_slot(nvs, BUDGET_B)?;
        let current = match (a, b) {
            (None, None) => (0, 0, BUDGET_B),
            (Some((seq, used)), None) => (seq, used, BUDGET_A),
            (None, Some((seq, used))) => (seq, used, BUDGET_A),
            (Some((seq_a, used_a)), Some((seq_b, used_b))) if seq_a > seq_b => {
                if used_a < used_b {
                    return Err("cumulative budget decreased; refusing payment".into());
                }
                (seq_a, used_a, BUDGET_B)
            }
            (Some((seq_a, _)), Some((seq_b, _))) if seq_a == seq_b => {
                return Err("duplicate cumulative budget generation; refusing payment".into());
            }
            (Some((_, used_a)), Some((seq_b, used_b))) => {
                if used_b < used_a {
                    return Err("cumulative budget decreased; refusing payment".into());
                }
                (seq_b, used_b, BUDGET_A)
            }
        };
        let Some(next_used) = current.1.checked_add(amount) else {
            return Ok(false);
        };
        if next_used > cap {
            return Ok(false);
        }
        let Some(generation) = current.0.checked_add(1) else {
            return Ok(false);
        };
        let mut record = [0u8; 28];
        record[..8].copy_from_slice(&generation.to_le_bytes());
        record[8..24].copy_from_slice(&next_used.to_le_bytes());
        let checksum = crc32(&record[..24]);
        record[24..].copy_from_slice(&checksum.to_le_bytes());
        nvs.set_blob(current.2, &record)?;
        Ok(true)
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
            }
        }
        !crc
    }

    fn parse_positive_atomic(raw: &str) -> Option<u128> {
        if raw.is_empty()
            || raw == "0"
            || raw.starts_with('0')
            || !raw.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        raw.parse().ok()
    }

    fn load_or_create_wallet(nvs: &mut EspDefaultNvs) -> Result<Wallet> {
        let mut bytes = Zeroizing::new([0; 32]);
        match nvs.get_blob(KEY, &mut bytes[..])? {
            Some(key) if key.len() == 32 => return Ok(Wallet::from_bytes(&bytes)?),
            Some(_) => return Err("stored wallet has invalid length; refusing to overwrite".into()),
            None => (),
        }
        for _ in 0..8 {
            getrandom::getrandom(&mut bytes[..]).map_err(|_| "hardware RNG failed")?;
            if let Ok(wallet) = Wallet::from_bytes(&bytes) {
                nvs.set_blob(KEY, &bytes[..])?;
                return Ok(wallet);
            }
        }
        Err("hardware RNG did not generate a valid wallet key".into())
    }

    fn https_get(url: &str, signature: Option<&str>) -> Result<Response> {
        let mut client = Client::wrap(EspHttpConnection::new(&HttpConfiguration {
            buffer_size: Some(MAX_HEADER_LEN + 1024),
            buffer_size_tx: Some(MAX_HEADER_LEN + 1024),
            timeout: Some(Duration::from_secs(90)),
            follow_redirects_policy: FollowRedirectsPolicy::FollowNone,
            crt_bundle_attach: Some(esp_idf_svc::sys::esp_crt_bundle_attach),
            ..Default::default()
        })?);
        let mut headers = vec![
            ("Accept", "application/json"),
            ("Accept-Encoding", "identity"),
            ("Connection", "close"),
        ];
        if let Some(signature) = signature {
            headers.push((PAYMENT_SIGNATURE, signature));
        }
        let mut response = client.request(Method::Get, url, &headers)?.submit()?;
        let status = response.status();
        let header = |name| {
            response
                .header(name)
                .filter(|value| value.len() <= MAX_HEADER_LEN)
                .map(str::to_owned)
        };
        let mut result = Response {
            status,
            ..Default::default()
        };
        if status == 402 && signature.is_none() {
            result.payment_required = header(PAYMENT_REQUIRED);
        } else if (200..300).contains(&status) {
            if signature.is_some() {
                result.payment_response = header(PAYMENT_RESPONSE);
            }
            let mut preview = [0; BODY_PREVIEW_LEN];
            let mut len = 0;
            while len < preview.len() {
                match response.read(&mut preview[len..]) {
                    Ok(0) | Err(_) => break, // Receipt is independent of the optional body preview.
                    Ok(count) => len += count,
                }
            }
            result.body = String::from_utf8_lossy(&preview[..len]).into_owned();
        }
        Ok(result)
    }

    fn print_quote(quote: &Quote) {
        const SCALE: u128 = 1_000_000_000_000_000_000;
        println!(
            "Quote: {}.{:018} pieUSD to {}",
            quote.amount / SCALE,
            quote.amount % SCALE,
            quote.pay_to,
        );
    }
}
