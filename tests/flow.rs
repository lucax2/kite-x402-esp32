use std::cell::{Cell, RefCell};

use base64::{engine::general_purpose::STANDARD, Engine};
use kite_x402_esp32::{get_once, Error, Outcome, Policy, Response, Wallet, ASSET, NETWORK};
use serde_json::{json, Value};

const URL: &str = "https://merchant.example/v1/forecast?latitude=22.32&longitude=114.17";
const PAY_TO: &str = "0x1234567890abcdef1234567890abcdef12345678";
const AMOUNT: &str = "1000000000000000";
const TX: &str = "0x0202020202020202020202020202020202020202020202020202020202020202";
const NOW: u64 = 1_767_225_600;
const NONCE: [u8; 32] = [0x42; 32];

fn wallet() -> Wallet {
    // Public fixed test key. Never fund this address.
    let mut secret = [0; 32];
    secret[31] = 1;
    Wallet::from_bytes(&secret).unwrap()
}

fn offer() -> Value {
    json!({
        "scheme": "exact", "network": NETWORK, "asset": ASSET, "payTo": PAY_TO,
        "amount": AMOUNT, "maxTimeoutSeconds": 300,
        "extra": {"name": "pieUSD", "version": "1", "memo": "preserve this metadata"}
    })
}

fn challenge(offers: Vec<Value>) -> Value {
    json!({"x402Version": 2, "resource": {"url": URL, "mimeType": "application/json"}, "accepts": offers})
}

fn encoded(value: &Value) -> String {
    STANDARD.encode(value.to_string())
}

fn requires(value: &Value) -> Response {
    Response {
        status: 402,
        payment_required: Some(encoded(value)),
        ..Default::default()
    }
}

fn policy() -> Policy {
    Policy::new(URL, PAY_TO, AMOUNT).unwrap()
}

#[test]
fn valid_quote_is_paid_automatically_with_foundry_eip712_signature() {
    let mut wrong = offer();
    wrong["network"] = json!("eip155:2366");
    let mut valid = offer();
    valid["payTo"] = json!("0x1234567890ABCDEF1234567890ABCDEF12345678");
    let challenge = challenge(vec![wrong, valid.clone()]);
    let wallet = wallet();
    let calls = Cell::new(0);
    let observed = RefCell::new(None);
    let result = get_once(
        &policy(), &wallet,
        |url, signature| {
            assert_eq!(url, URL);
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                assert!(signature.is_none());
                return Ok(requires(&challenge));
            }
            let sent: Value = serde_json::from_slice(&STANDARD.decode(signature.unwrap()).unwrap()).unwrap();
            assert_eq!(sent["x402Version"], 2);
            assert_eq!(sent["accepted"], valid);
            assert_eq!(sent["resource"], challenge["resource"]);
            let reference: Value = serde_json::from_str(include_str!("fixtures/eip712.json")).unwrap();
            assert_eq!(sent["payload"]["authorization"], reference["message"]);
            assert_eq!(sent["payload"]["signature"], include_str!("fixtures/eip712.signature").trim());
            assert_eq!(observed.borrow().as_deref(), sent["payload"]["authorization"]["nonce"].as_str());
            Ok(Response {
                status: 200, body: "weather".into(),
                payment_response: Some(encoded(&json!({"success": true, "network": NETWORK, "transaction": TX, "payer": wallet.address()}))),
                ..Default::default()
            })
        },
        |quote| {
            assert_eq!(quote.amount.to_string(), AMOUNT);
            assert_eq!(quote.pay_to, PAY_TO);
            assert_eq!(quote.timeout, 120);
        },
        || Some(NOW), || Some(NONCE), |_| true, |nonce| *observed.borrow_mut() = Some(nonce.to_owned()),
    ).unwrap();
    assert!(
        matches!(result, Outcome::Paid { status: 200, transaction, body, .. } if transaction == TX && body == "weather")
    );
    assert_eq!(calls.get(), 2);
}

#[test]
fn deny_incompatible_or_over_budget_offers_before_signing() {
    for (field, value) in [
        ("scheme", json!("upto")),
        ("network", json!("eip155:2366")),
        ("asset", json!(PAY_TO)),
        ("payTo", json!(ASSET)),
        ("amount", json!("1000000000000001")),
        ("amount", json!("0")),
        ("amount", json!("01")),
        ("amount", json!("1e15")),
        ("amount", json!(123)),
        ("amount", json!("340282366920938463463374607431768211456")),
        ("maxTimeoutSeconds", json!(0)),
        ("extra", json!({"name":"pieUSD","version":"2"})),
        (
            "extra",
            json!({"name":"pieUSD","version":"1","assetTransferMethod":"permit2"}),
        ),
    ] {
        let mut invalid = offer();
        invalid[field] = value;
        let result = run_unsigned(requires(&challenge(vec![invalid])));
        assert!(
            matches!(result, Err(Error::NoOffer)),
            "field: {field}, result: {result:?}"
        );
    }
}

fn run_unsigned(response: Response) -> Result<Outcome, Error> {
    let mut response = Some(response);
    get_once(
        &policy(),
        &wallet(),
        |_, signature| {
            assert!(signature.is_none());
            Ok(response.take().expect("only one GET"))
        },
        |_| panic!("must not accept a quote"),
        || panic!("must not read clock"),
        || panic!("must not create nonce"),
        |_| panic!("must not reserve budget"),
        |_| panic!("must not sign"),
    )
}

#[test]
fn matching_relative_resource_is_paid_at_the_pinned_url() {
    let mut challenge = challenge(vec![offer()]);
    challenge["resource"]["url"] = json!("/v1/forecast?latitude=22.32&longitude=114.17");
    let mut calls = 0;
    let result = get_once(
        &policy(),
        &wallet(),
        |url, signature| {
            assert_eq!(url, URL);
            calls += 1;
            if calls == 1 {
                assert!(signature.is_none());
                return Ok(requires(&challenge));
            }
            assert_eq!(calls, 2);
            assert!(signature.is_some());
            Ok(Response {
                status: 200,
                payment_response: Some(encoded(
                    &json!({"success":true,"network":NETWORK,"transaction":TX}),
                )),
                ..Default::default()
            })
        },
        |_| (),
        || Some(NOW),
        || Some(NONCE),
        |_| true,
        |_| (),
    )
    .unwrap();
    assert_eq!(calls, 2);
    assert!(matches!(result, Outcome::Paid { transaction, .. } if transaction == TX));
}

#[test]
fn rejects_wrong_resource_versions_and_malformed_headers() {
    for url in [
        "https://other.example/v1/forecast?latitude=22.32&longitude=114.17",
        "http://merchant.example/v1/forecast?latitude=22.32&longitude=114.17",
        "https://merchant.example/v1/forecast?latitude=7",
        "//merchant.example/v1/forecast?latitude=22.32&longitude=114.17",
    ] {
        let mut wrong = challenge(vec![offer()]);
        wrong["resource"]["url"] = json!(url);
        assert!(matches!(
            run_unsigned(requires(&wrong)),
            Err(Error::Resource)
        ));
    }
    let mut wrong = challenge(vec![offer()]);
    wrong["x402Version"] = json!(1);
    assert!(matches!(
        run_unsigned(requires(&wrong)),
        Err(Error::Version)
    ));
    for header in [
        None,
        Some("not base64".into()),
        Some(STANDARD.encode("{}")),
        Some("A".repeat(8193)),
    ] {
        assert!(matches!(
            run_unsigned(Response {
                status: 402,
                payment_required: header,
                ..Default::default()
            }),
            Err(Error::Header("PAYMENT-REQUIRED"))
        ));
    }
}

#[test]
fn initial_free_response_is_not_paid_and_redirect_is_not_followed() {
    assert_eq!(
        run_unsigned(Response {
            status: 200,
            body: "free".into(),
            ..Default::default()
        })
        .unwrap(),
        Outcome::Free {
            status: 200,
            body: "free".into()
        }
    );
    assert!(matches!(
        run_unsigned(Response {
            status: 307,
            ..Default::default()
        }),
        Err(Error::Status(307))
    ));
}

#[test]
fn unsigned_only_when_clock_or_entropy_fails() {
    for (now, nonce) in [
        (None, Some(NONCE)),
        (Some(0), Some(NONCE)),
        (Some(NOW), None),
        (Some(NOW), Some([0; 32])),
    ] {
        let result = get_once(
            &policy(),
            &wallet(),
            |_, signature| {
                assert!(signature.is_none());
                Ok(requires(&challenge(vec![offer()])))
            },
            |_| (),
            || now,
            || nonce,
            |_| unreachable!(),
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(Error::Clock | Error::Nonce)));
    }
}

#[test]
fn errors_after_sending_payment_never_trigger_another_payment() {
    let bad_receipts = [
        None,
        Some(encoded(
            &json!({"success":false,"network":NETWORK,"transaction":TX}),
        )),
        Some(encoded(
            &json!({"success":true,"network":"eip155:2366","transaction":TX}),
        )),
        Some(encoded(
            &json!({"success":true,"network":NETWORK,"transaction":"0xabc"}),
        )),
        Some(encoded(
            &json!({"success":true,"network":NETWORK,"transaction":TX,"payer":PAY_TO}),
        )),
    ];
    for (status, receipt) in bad_receipts.into_iter().map(|r| (Some(200), r)).chain([
        (Some(402), None),
        (Some(503), None),
        (Some(307), None),
        (None, None),
    ]) {
        let mut calls = 0;
        let result = get_once(
            &policy(),
            &wallet(),
            |_, signature| {
                calls += 1;
                if calls == 1 {
                    return Ok(requires(&challenge(vec![offer()])));
                }
                assert_eq!(calls, 2);
                assert!(signature.is_some());
                let status =
                    status.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
                Ok(Response {
                    status,
                    payment_response: receipt.clone(),
                    ..Default::default()
                })
            },
            |_| (),
            || Some(NOW),
            || Some(NONCE),
            |_| true,
            |_| (),
        )
        .unwrap();
        assert_eq!(calls, 2);
        assert!(
            matches!(result, Outcome::Uncertain { nonce, .. } if nonce == format!("0x{}", hex::encode(NONCE)))
        );
    }
}

#[test]
fn refuses_unsafe_configuration() {
    for url in [
        "http://merchant.example",
        "https://user:pass@merchant.example",
        "https://merchant.example/#fragment",
        "/forecast",
    ] {
        assert!(matches!(
            Policy::new(url, PAY_TO, AMOUNT),
            Err(Error::Endpoint)
        ));
    }
    assert!(matches!(
        Policy::new(URL, "0x0000000000000000000000000000000000000000", AMOUNT),
        Err(Error::Address)
    ));
    for cap in ["", "0", "+1", "0.001", "00", "1e15"] {
        assert!(matches!(Policy::new(URL, PAY_TO, cap), Err(Error::Cap)));
    }
}

#[test]
fn budget_is_reserved_before_signed_request_and_denial_never_pays() {
    let mut reserved = 0u128;
    let result = get_once(
        &policy(),
        &wallet(),
        |_, signature| {
            if signature.is_some() {
                panic!("must not send a signed GET after budget denial");
            }
            Ok(requires(&challenge(vec![offer()])))
        },
        |_| (),
        || Some(NOW),
        || Some(NONCE),
        |amount| {
            let Some(next) = reserved.checked_add(amount) else {
                return false;
            };
            if next > AMOUNT.parse::<u128>().unwrap() - 1 {
                return false;
            }
            reserved = next;
            true
        },
        |_| unreachable!(),
    );
    assert!(matches!(result, Err(Error::Budget)));
    assert_eq!(reserved, 0);
}
