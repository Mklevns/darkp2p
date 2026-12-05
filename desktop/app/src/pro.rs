//! Buying Pro from the app: `/api/checkout` makes an invoice, which opens in
//! the browser, and `/api/claim` later returns the token. The answers are
//! read here; the schedule is `os_integration::claims`.

use std::io;
use std::time::Duration;

use os_integration::claims::{ClaimReply, PendingClaim, Tier, is_now_payments_id, is_order_id};
use os_integration::keychain::is_token;
use protocol::json::{self, JsonValue};
use transport::http::{self, Method, Response};
use transport::{NetworkProfile, ServerEndpoint};

/// Longest invoice URL accepted.
const MAX_URL_BYTES: usize = 2048;

/// What `/api/checkout` answered.
pub enum CheckoutResult {
    /// Pay at `invoice_url`; keep `claim` until its token arrives.
    Created {
        invoice_url: String,
        claim: PendingClaim,
    },
    /// The server sells no Pro (404).
    Disabled,
    /// Too many checkouts from here: try later.
    RateLimited,
    Unavailable,
}

impl std::fmt::Debug for CheckoutResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Created { .. } => "Created(***)",
            Self::Disabled => "Disabled",
            Self::RateLimited => "RateLimited",
            Self::Unavailable => "Unavailable",
        })
    }
}

/// An https URL with a host and no user name, printable ASCII: the only
/// kind handed to the browser.
pub fn is_invoice_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= MAX_URL_BYTES
        && !authority.is_empty()
        && !authority.contains('@')
        && url.bytes().all(|b| b.is_ascii_graphic())
}

fn object(r: &Response) -> Option<json::JsonObject> {
    let v = json::parse_utf8(&r.body).ok()?;
    v.as_obj().cloned()
}

pub fn parse_checkout(r: &Response, now_ms: u64) -> CheckoutResult {
    match r.status {
        200 => {}
        404 => return CheckoutResult::Disabled,
        429 => return CheckoutResult::RateLimited,
        _ => return CheckoutResult::Unavailable,
    }
    let Some(o) = object(r) else {
        return CheckoutResult::Unavailable;
    };
    let text = |k: &str| o.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    let (Some(invoice_url), Some(order_id)) = (text("invoiceUrl"), text("orderId")) else {
        return CheckoutResult::Unavailable;
    };
    if !is_invoice_url(&invoice_url) || !is_order_id(&order_id) {
        return CheckoutResult::Unavailable;
    }
    let invoice_id = text("invoiceId").filter(|i| is_now_payments_id(i));
    // Without an invoice ID the token could only be claimed with the payment
    // ID, which reaches the browser, not the app.
    match PendingClaim::new(order_id, now_ms, invoice_id, None) {
        Some(claim) => CheckoutResult::Created { invoice_url, claim },
        None => CheckoutResult::Unavailable,
    }
}

/// None: the request failed and says nothing about the claim.
pub fn parse_claim(r: &Response) -> Option<ClaimReply> {
    match r.status {
        200 => {
            let o = object(r)?;
            let ready = o.get("ready").and_then(JsonValue::as_bool) == Some(true);
            let token = o.get("token").and_then(JsonValue::as_str);
            match (ready, token) {
                (true, Some(t)) if is_token(t) => Some(ClaimReply::Token(t.to_owned())),
                (true, _) => None,
                (false, _) => Some(ClaimReply::Pending {
                    partially_paid: o.get("status").and_then(JsonValue::as_str)
                        == Some("partially_paid"),
                    retry_after: r.retry_after,
                }),
            }
        }
        // Unknown, not paid yet, or past the window: the schedule decides.
        404 => Some(ClaimReply::Pending {
            partially_paid: false,
            retry_after: None,
        }),
        429 | 503 => Some(ClaimReply::Pending {
            partially_paid: false,
            retry_after: r.retry_after.or(Some(Duration::from_secs(60))),
        }),
        _ => None,
    }
}

fn endpoint(origin: &str) -> io::Result<ServerEndpoint> {
    ServerEndpoint::new(origin).ok_or_else(|| io::Error::other("not a server origin"))
}

pub async fn checkout(
    origin: &str,
    profile: &NetworkProfile,
    tier: Tier,
    now_ms: u64,
) -> io::Result<CheckoutResult> {
    let body = json::stringify(&json::obj([("tier", Some(json::str(tier.name())))]));
    let r = http::request(
        &endpoint(origin)?,
        profile,
        Method::Post,
        "/api/checkout",
        Some(&body),
    )
    .await?;
    Ok(parse_checkout(&r, now_ms))
}

pub async fn claim(
    origin: &str,
    profile: &NetworkProfile,
    claim: &PendingClaim,
) -> Option<ClaimReply> {
    let path = format!("/api/claim?{}", claim.query());
    let r = http::request(&endpoint(origin).ok()?, profile, Method::Get, &path, None)
        .await
        .ok()?;
    parse_claim(&r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(status: u16, body: &str) -> Response {
        Response {
            status,
            retry_after: None,
            body: body.as_bytes().to_vec(),
        }
    }

    const ORDER: &str = "pro-30d:0123456789abcdef0123456789abcdef";

    #[test]
    fn checkout_answers() {
        let ok = resp(
            200,
            &format!(
                r#"{{"invoiceUrl":"https://nowpayments.io/payment/?iid=123","invoiceId":"123","orderId":"{ORDER}"}}"#
            ),
        );
        match parse_checkout(&ok, 5) {
            CheckoutResult::Created { invoice_url, claim } => {
                assert_eq!(invoice_url, "https://nowpayments.io/payment/?iid=123");
                assert_eq!(claim.invoice_id.as_deref(), Some("123"));
                assert_eq!(claim.started_at_ms, 5);
            }
            other => panic!("{other:?}"),
        }
        for (status, body) in [
            (
                200,
                format!(
                    r#"{{"invoiceUrl":"http://x.example/","invoiceId":"1","orderId":"{ORDER}"}}"#
                ),
            ),
            (
                200,
                format!(
                    r#"{{"invoiceUrl":"https://u@x.example/","invoiceId":"1","orderId":"{ORDER}"}}"#
                ),
            ),
            (
                200,
                format!(
                    r#"{{"invoiceUrl":"https://x.example/","invoiceId":null,"orderId":"{ORDER}"}}"#
                ),
            ),
            (
                200,
                r#"{"invoiceUrl":"https://x.example/","invoiceId":"1","orderId":"pro-30d:x"}"#
                    .to_owned(),
            ),
            (200, "not json".to_owned()),
            (502, "{}".to_owned()),
        ] {
            assert!(
                matches!(
                    parse_checkout(&resp(status, &body), 0),
                    CheckoutResult::Unavailable
                ),
                "{body}"
            );
        }
        assert!(matches!(
            parse_checkout(&resp(404, "{}"), 0),
            CheckoutResult::Disabled
        ));
        assert!(matches!(
            parse_checkout(&resp(429, "{}"), 0),
            CheckoutResult::RateLimited
        ));
    }

    #[test]
    fn claim_answers() {
        assert_eq!(
            parse_claim(&resp(200, r#"{"ready":true,"token":"v2.abc"}"#)),
            Some(ClaimReply::Token("v2.abc".into()))
        );
        assert_eq!(
            parse_claim(&resp(200, r#"{"ready":true,"token":"a b"}"#)),
            None
        );
        assert_eq!(
            parse_claim(&resp(200, r#"{"ready":false,"status":"partially_paid"}"#)),
            Some(ClaimReply::Pending {
                partially_paid: true,
                retry_after: None
            })
        );
        assert_eq!(
            parse_claim(&resp(404, r#"{"ready":false}"#)),
            Some(ClaimReply::Pending {
                partially_paid: false,
                retry_after: None
            })
        );
        let mut busy = resp(503, "{}");
        busy.retry_after = Some(Duration::from_secs(120));
        assert_eq!(
            parse_claim(&busy),
            Some(ClaimReply::Pending {
                partially_paid: false,
                retry_after: Some(Duration::from_secs(120))
            })
        );
        assert_eq!(parse_claim(&resp(500, "{}")), None);
    }

    #[test]
    fn invoice_urls() {
        assert!(is_invoice_url("https://nowpayments.io/payment/?iid=1"));
        for bad in [
            "http://nowpayments.io/",
            "https://",
            "https://a@b/",
            "https://a b/",
            "javascript:alert(1)",
        ] {
            assert!(!is_invoice_url(bad), "{bad}");
        }
    }
}
