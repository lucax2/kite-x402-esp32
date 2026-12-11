//! One-shot x402 v2 GET client for Kite Testnet's `exact` EIP-3009 scheme.
//! HTTPS, the clock, and a cryptographic nonce source are supplied by the caller.

mod wallet;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use thiserror::Error;
use url::Url;
pub use wallet::Wallet;
use wallet::{decode_address, hex_prefixed};

pub const NETWORK: &str = "eip155:2368";
pub const ASSET: &str = "0x38129cf4CE5E183eFF248F42A7D345Bb1B47621A";
const CHAIN_ID: u64 = 2368;
const TOKEN_NAME: &str = "pieUSD";
const TOKEN_VERSION: &str = "1";
pub const PAYMENT_REQUIRED: &str = "PAYMENT-REQUIRED";
pub const PAYMENT_SIGNATURE: &str = "PAYMENT-SIGNATURE";
pub const PAYMENT_RESPONSE: &str = "PAYMENT-RESPONSE";
pub const MAX_HEADER_LEN: usize = 8192;
const MAX_TTL_SECS: u64 = 120;
const CLOCK_SKEW_SECS: u64 = 5;
const EARLIEST_TIME: u64 = 1_704_067_200; // 2024-01-01 UTC, catches unsynchronized clocks.

type Fallible<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("endpoint must be an absolute HTTPS URL without credentials or a fragment")]
    Endpoint,
    #[error("invalid nonzero EVM address")]
    Address,
    #[error("invalid secp256k1 private key")]
    Key,
    #[error("cannot create Ethereum signature")]
    Signing,
    #[error("maximum amount must be a positive integer in atomic pieUSD units (u128)")]
    Cap,
    #[error("invalid or oversized {0} header")]
    Header(&'static str),
    #[error("unsupported x402 challenge version")]
    Version,
    #[error("challenge resource does not match the configured endpoint")]
    Resource,
    #[error("no offer matches Kite Testnet pieUSD EIP-3009, the pinned recipient, and price cap")]
    NoOffer,
    #[error("initial GET returned HTTP {0}, expected 2xx or 402")]
    Status(u16),
    #[error("clock not ready or out of range")]
    Clock,
    #[error("cumulative payment budget would be exceeded or could not be reserved")]
    Budget,
    #[error("nonce source failed or returned an all-zero nonce")]
    Nonce,
    #[error("initial HTTPS request failed: {0}")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub struct Policy {
    endpoint: Url,
    pay_to: [u8; 20],
    max_amount: u128,
}

impl Policy {
    pub fn new(endpoint: &str, pay_to: &str, max_atomic: &str) -> Result<Self, Error> {
        let endpoint = Url::parse(endpoint).map_err(|_| Error::Endpoint)?;
        if endpoint.scheme() != "https"
            || endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::Endpoint);
        }
        Ok(Self {
            endpoint,
            pay_to: decode_address(pay_to)?,
            max_amount: parse_amount(max_atomic).ok_or(Error::Cap)?,
        })
    }

    fn quote(&self, header: &str) -> Result<Quote, Error> {
        let challenge: Challenge = decode_header(header, PAYMENT_REQUIRED)?;
        if challenge.x402_version != 2 {
            return Err(Error::Version);
        }
        let raw_url = &challenge.resource.url;
        let advertised = if raw_url.starts_with('/') && !raw_url.starts_with("//") {
            self.endpoint.join(raw_url)
        } else {
            Url::parse(raw_url)
        };
        if advertised.as_ref() != Ok(&self.endpoint) {
            return Err(Error::Resource);
        }
        let (accepted, amount, timeout) = challenge
            .accepts
            .into_iter()
            .find_map(|raw| {
                let req: Requirements = Requirements::deserialize(&raw).ok()?;
                let amount = parse_amount(&req.amount)?;
                if req.scheme != "exact"
                    || req.network != NETWORK
                    || decode_address(&req.asset).ok()? != decode_address(ASSET).ok()?
                    || decode_address(&req.pay_to).ok()? != self.pay_to
                    || req.extra.name != TOKEN_NAME
                    || req.extra.version != TOKEN_VERSION
                    || req
                        .extra
                        .asset_transfer_method
                        .as_ref()
                        .is_some_and(|m| m != "eip3009")
                    || req.timeout == 0
                    || amount > self.max_amount
                {
                    return None;
                }
                Some((raw, amount, req.timeout.min(MAX_TTL_SECS)))
            })
            .ok_or(Error::NoOffer)?;
        Ok(Quote {
            amount,
            timeout,
            pay_to: hex_prefixed(self.pay_to),
            resource: challenge.resource,
            accepted,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Challenge {
    x402_version: u32,
    resource: Resource,
    accepts: Vec<Value>,
}

#[derive(Deserialize)]
struct Resource {
    url: String,
    #[serde(flatten)]
    metadata: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requirements {
    scheme: String,
    network: String,
    asset: String,
    pay_to: String,
    amount: String,
    #[serde(rename = "maxTimeoutSeconds")]
    timeout: u64,
    extra: Extra,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Extra {
    name: String,
    version: String,
    asset_transfer_method: Option<String>,
}

pub struct Quote {
    pub amount: u128,
    pub timeout: u64,
    pub pay_to: String,
    resource: Resource,
    accepted: Value,
}

/// Minimal response from the HTTP transport. A body preview is optional.
#[derive(Default)]
pub struct Response {
    pub status: u16,
    pub payment_required: Option<String>,
    pub payment_response: Option<String>,
    pub body: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Free {
        status: u16,
        body: String,
    },
    /// A successful receipt reported by the service, not an independent on-chain check.
    Paid {
        nonce: String,
        transaction: String,
        status: u16,
        body: String,
    },
    /// An authorization may have reached the merchant. Do not automatically submit another.
    Uncertain {
        nonce: String,
        reason: String,
    },
}

/// Run one unsigned GET and automatically send at most one signed GET for a matching quote.
/// `get` must verify TLS, disallow redirects and never automatically retry a signed request.
/// `observe_quote` reports a matching quote before signing.
/// `reserve_budget` must durably reserve the amount before the signed GET; reservations are
/// intentionally not refunded after an uncertain outcome. `observe_nonce` runs before the
/// signed GET so callers can record it for reconciliation.
/// The clock returns Unix seconds; the nonce callback must return 32 cryptographically random bytes.
#[allow(clippy::too_many_arguments)]
pub fn get_once(
    policy: &Policy,
    wallet: &Wallet,
    mut get: impl FnMut(&str, Option<&str>) -> Fallible<Response>,
    observe_quote: impl FnOnce(&Quote),
    now: impl FnOnce() -> Option<u64>,
    nonce: impl FnOnce() -> Option<[u8; 32]>,
    reserve_budget: impl FnOnce(u128) -> bool,
    observe_nonce: impl FnOnce(&str),
) -> Result<Outcome, Error> {
    let url = policy.endpoint.as_str();
    let first = get(url, None).map_err(Error::Transport)?;
    if is_success(first.status) {
        return Ok(Outcome::Free {
            status: first.status,
            body: first.body,
        });
    }
    if first.status != 402 {
        return Err(Error::Status(first.status));
    }
    let quote = policy.quote(
        first
            .payment_required
            .as_deref()
            .ok_or(Error::Header(PAYMENT_REQUIRED))?,
    )?;
    observe_quote(&quote);
    let now = now()
        .filter(|&time| time >= EARLIEST_TIME)
        .ok_or(Error::Clock)?;
    let before = now.checked_add(quote.timeout).ok_or(Error::Clock)?;
    let nonce = nonce()
        .filter(|bytes| *bytes != [0; 32])
        .ok_or(Error::Nonce)?;
    let nonce_hex = hex_prefixed(nonce);
    let recipient = policy.pay_to;
    let after = now - CLOCK_SKEW_SECS;
    let signature = wallet.sign(recipient, quote.amount, after, before, nonce)?;
    let mut resource = quote.resource.metadata;
    resource.insert("url".into(), Value::String(quote.resource.url));
    let payload = json!({
        "x402Version": 2,
        "resource": resource,
        "accepted": quote.accepted,
        "payload": {
            "signature": signature,
            "authorization": {
                "from": wallet.address(), "to": hex_prefixed(recipient), "value": quote.amount.to_string(),
                "validAfter": after.to_string(), "validBefore": before.to_string(), "nonce": nonce_hex,
            }
        }
    });
    let header = STANDARD.encode(payload.to_string());
    if header.len() > MAX_HEADER_LEN {
        return Err(Error::Header(PAYMENT_SIGNATURE));
    }
    if !reserve_budget(quote.amount) {
        return Err(Error::Budget);
    }
    observe_nonce(&nonce_hex);
    match get(url, Some(&header)) {
        Ok(response) if is_success(response.status) => {
            match receipt_transaction(response.payment_response.as_deref(), wallet) {
                Some(transaction) => Ok(Outcome::Paid {
                    nonce: nonce_hex,
                    transaction,
                    status: response.status,
                    body: response.body,
                }),
                None => Ok(Outcome::Uncertain {
                    nonce: nonce_hex,
                    reason: "successful HTTP response without a valid settlement receipt".into(),
                }),
            }
        }
        Ok(response) => Ok(Outcome::Uncertain {
            nonce: nonce_hex,
            reason: format!("signed GET returned HTTP {}", response.status),
        }),
        Err(_) => Ok(Outcome::Uncertain {
            nonce: nonce_hex,
            reason: "signed HTTPS request failed".into(),
        }),
    }
}

#[derive(Deserialize)]
struct Receipt {
    success: bool,
    network: String,
    transaction: String,
    payer: Option<String>,
}

fn receipt_transaction(header: Option<&str>, wallet: &Wallet) -> Option<String> {
    let receipt: Receipt = decode_header(header?, PAYMENT_RESPONSE).ok()?;
    let mut hash = [0; 32];
    hex::decode_to_slice(receipt.transaction.strip_prefix("0x")?, &mut hash).ok()?;
    if !receipt.success || receipt.network != NETWORK || hash == [0; 32] {
        return None;
    }
    if let Some(payer) = receipt.payer {
        if decode_address(&payer).ok()? != wallet.address_bytes() {
            return None;
        }
    }
    Some(receipt.transaction)
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

fn decode_header<T: serde::de::DeserializeOwned>(
    header: &str,
    name: &'static str,
) -> Result<T, Error> {
    if header.is_empty() || header.len() > MAX_HEADER_LEN {
        return Err(Error::Header(name));
    }
    let bytes = STANDARD.decode(header).map_err(|_| Error::Header(name))?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Header(name))
}

fn parse_amount(raw: &str) -> Option<u128> {
    if raw.starts_with('0') || raw.bytes().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}
