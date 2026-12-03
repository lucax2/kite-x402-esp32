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
    const BODY_PREVIEW_LEN: usize = 2048;

    pub fn run() -> Result<()> {
        let partition = EspDefaultNvsPartition::take_with(false)?;
        let policy = Policy::new(
            option_env!("KITE_API_URL").ok_or("set KITE_API_URL at build time")?,
            option_env!("KITE_PAY_TO").ok_or("set KITE_PAY_TO at build time")?,
            option_env!("KITE_MAX_ATOMIC").ok_or("set KITE_MAX_ATOMIC at build time")?,
        )?;
        let ssid = option_env!("WIFI_SSID").ok_or("set WIFI_SSID at build time")?;
        let password = option_env!("WIFI_PASSWORD").ok_or("set WIFI_PASSWORD at build time")?;
        let peripherals = Peripherals::take()?;
        let events = EspSystemEventLoop::take()?;
        let mut wifi = BlockingWifi::wrap(
            EspWifi::new(peripherals.modem, events.clone(), Some(partition.clone()))?,
            events,
        )?;
        wifi.set_configuration(&Configuration::Client(ClientConfiguration {
            ssid: ssid.try_into().map_err(|_| "invalid Wi-Fi SSID")?,
            password: password.try_into().map_err(|_| "invalid Wi-Fi password")?,
            auth_method: AuthMethod::WPA2Personal,
            ..Default::default()
        }))?;
        wifi.start()?;
        wifi.connect()?;
        wifi.wait_netif_up()?;

        // ESP32-S3's hardware RNG has its continuous RF entropy source while Wi-Fi is enabled.
        let mut nvs = EspDefaultNvs::new(partition, "kite-wallet", true)?;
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
