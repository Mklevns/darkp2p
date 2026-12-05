//! The Pro checkout's claim: after `/api/checkout` the app keeps the order ID
//! (the claim secret) and the invoice ID in the keychain, and asks
//! `/api/claim` for the token at most every five minutes, for at most 48
//! hours, across restarts. This is the schedule and the bookkeeping; the
//! request itself is the caller's.

use std::time::Duration;

/// The server keeps a paid token claimable for 48 hours.
pub const MAX_AGE: Duration = Duration::from_secs(48 * 3600);
/// At most one request every five minutes.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// A `Retry-After` longer than this is cut to it.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The tiers `/api/checkout` sells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Day,
    Month,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Self::Day => "pro-1d",
            Self::Month => "pro-30d",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pro-1d" => Some(Self::Day),
            "pro-30d" => Some(Self::Month),
            _ => None,
        }
    }
}

/// `<tier>:<32 lowercase hex>`, as the server makes it.
pub fn is_order_id(s: &str) -> bool {
    s.split_once(':').is_some_and(|(tier, hex)| {
        Tier::from_name(tier).is_some()
            && hex.len() == 32
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// NOWPayments' payment and invoice IDs: a decimal integer without a leading zero.
pub fn is_now_payments_id(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) && !s.starts_with('0')
}

/// What the page keeps as `darkp2p_pending_claim`.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingClaim {
    /// The claim secret.
    pub order_id: String,
    pub started_at_ms: u64,
    pub invoice_id: Option<String>,
    pub payment_id: Option<String>,
}

impl std::fmt::Debug for PendingClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingClaim(***)")
    }
}

impl PendingClaim {
    /// None unless the order ID and at least one usable NOWPayments ID are well formed.
    pub fn new(
        order_id: String,
        started_at_ms: u64,
        invoice_id: Option<String>,
        payment_id: Option<String>,
    ) -> Option<Self> {
        let invoice_id = invoice_id.filter(|i| is_now_payments_id(i));
        let payment_id = payment_id.filter(|i| is_now_payments_id(i));
        (is_order_id(&order_id) && (invoice_id.is_some() || payment_id.is_some())).then_some(Self {
            order_id,
            started_at_ms,
            invoice_id,
            payment_id,
        })
    }

    /// The query of `/api/claim`: the payment ID if known, else the invoice ID.
    pub fn query(&self) -> String {
        let id = match (&self.payment_id, &self.invoice_id) {
            (Some(p), _) => format!("paymentId={p}"),
            (None, Some(i)) => format!("invoiceId={i}"),
            // `new` refuses a claim with neither.
            (None, None) => String::new(),
        };
        format!("{id}&orderId={}", self.order_id.replace(':', "%3A"))
    }
}

/// A claim and where and when to ask about it next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredClaim {
    pub origin: String,
    pub claim: PendingClaim,
    pub next_at_ms: u64,
}

impl StoredClaim {
    /// A claim just made: first asked about five minutes from now.
    pub fn started(origin: String, claim: PendingClaim) -> Self {
        let next_at_ms = claim.started_at_ms + ms(POLL_INTERVAL);
        Self {
            origin,
            claim,
            next_at_ms,
        }
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// When to ask next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    Now,
    In(Duration),
    /// 48 hours have passed: give the claim up.
    Expired,
}

pub fn due(claim: &StoredClaim, now_ms: u64) -> Due {
    if now_ms.saturating_sub(claim.claim.started_at_ms) > ms(MAX_AGE) {
        return Due::Expired;
    }
    // A clock set back would otherwise hold the claim for the difference.
    let next = claim.next_at_ms.min(now_ms + ms(POLL_INTERVAL));
    match next.checked_sub(now_ms) {
        Some(0) | None => Due::Now,
        Some(wait) => Due::In(Duration::from_millis(wait)),
    }
}

/// What one `/api/claim` request answered.
#[derive(Clone, PartialEq, Eq)]
pub enum ClaimReply {
    Token(String),
    /// Not (yet) paid. `partially_paid`: less than the invoice arrived.
    Pending {
        partially_paid: bool,
        retry_after: Option<Duration>,
    },
}

impl std::fmt::Debug for ClaimReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Token(_) => f.write_str("Token(***)"),
            Self::Pending {
                partially_paid,
                retry_after,
            } => write!(f, "Pending({partially_paid}, {retry_after:?})"),
        }
    }
}

/// What to do after a reply.
#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Save the token for `origin` and delete the claim.
    Paid { origin: String, token: String },
    /// Keep the claim, now due at its new `next_at_ms`. `tell_partial`: say,
    /// once, that the payment was short.
    Wait {
        claim: StoredClaim,
        tell_partial: bool,
    },
}

impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Paid { .. } => f.write_str("Paid(***)"),
            Self::Wait { tell_partial, .. } => write!(f, "Wait({tell_partial})"),
        }
    }
}

/// Applies a reply (or `None`: the request failed) to the claim.
/// `told_partial`: the user already heard about a short payment.
pub fn apply(
    mut claim: StoredClaim,
    reply: Option<ClaimReply>,
    now_ms: u64,
    told_partial: bool,
) -> Outcome {
    let (partial, retry_after) = match reply {
        Some(ClaimReply::Token(token)) => {
            return Outcome::Paid {
                origin: claim.origin,
                token,
            };
        }
        Some(ClaimReply::Pending {
            partially_paid,
            retry_after,
        }) => (partially_paid, retry_after),
        None => (false, None),
    };
    let wait = retry_after
        .map_or(POLL_INTERVAL, |r| r.min(MAX_RETRY_AFTER))
        .max(POLL_INTERVAL);
    claim.next_at_ms = now_ms + ms(wait);
    Outcome::Wait {
        claim,
        tell_partial: partial && !told_partial,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: &str = "pro-1d:0123456789abcdef0123456789abcdef";
    const MIN: u64 = 60_000;
    const HOUR: u64 = 60 * MIN;

    fn stored() -> StoredClaim {
        StoredClaim::started(
            "https://darkp2p.com".to_owned(),
            PendingClaim::new(ORDER.to_owned(), 10 * HOUR, Some("4242".to_owned()), None).unwrap(),
        )
    }

    #[test]
    fn ids_are_checked() {
        assert!(is_order_id(ORDER));
        assert!(is_order_id("pro-30d:ffffffffffffffffffffffffffffffff"));
        for bad in [
            "pro-7d:0123456789abcdef0123456789abcdef",
            "pro-1d:0123456789ABCDEF0123456789abcdef",
            "pro-1d:0123",
            "pro-1d",
            "",
        ] {
            assert!(!is_order_id(bad), "{bad}");
        }
        assert!(is_now_payments_id("1") && is_now_payments_id("12345678901234567890"));
        for bad in ["", "0", "012", "1a", "123456789012345678901", "-1"] {
            assert!(!is_now_payments_id(bad), "{bad}");
        }
        assert!(PendingClaim::new(ORDER.into(), 0, None, None).is_none());
        assert!(PendingClaim::new(ORDER.into(), 0, Some("x".into()), None).is_none());
        assert!(PendingClaim::new("x".into(), 0, Some("1".into()), None).is_none());
        assert_eq!(format!("{:?}", stored().claim), "PendingClaim(***)");
    }

    #[test]
    fn the_query_prefers_the_payment_id() {
        let mut c = stored().claim;
        assert_eq!(
            c.query(),
            format!("invoiceId=4242&orderId=pro-1d%3A{}", &ORDER[7..])
        );
        c.payment_id = Some("77".into());
        assert!(c.query().starts_with("paymentId=77&orderId="));
    }

    #[test]
    fn asked_every_five_minutes_for_48_hours() {
        let mut c = stored();
        let start = c.claim.started_at_ms;
        assert_eq!(due(&c, start), Due::In(POLL_INTERVAL));
        assert_eq!(due(&c, start + 5 * MIN), Due::Now);
        let mut now = start + 5 * MIN;
        let mut asked = 0;
        loop {
            match due(&c, now) {
                Due::Expired => break,
                Due::In(d) => now += ms(d),
                Due::Now => {
                    asked += 1;
                    match apply(c, None, now, false) {
                        Outcome::Wait { claim, .. } => c = claim,
                        other => panic!("{other:?}"),
                    }
                }
            }
        }
        // One request per five minutes over 48 hours, the first at minute 5.
        assert_eq!(asked, 48 * 12);
        assert!(now - start > ms(MAX_AGE));
    }

    #[test]
    fn a_restart_keeps_the_schedule() {
        let c = stored();
        // The app was closed for a day: asked at once on start.
        assert_eq!(due(&c, c.claim.started_at_ms + 24 * HOUR), Due::Now);
        // ...and given up after 48 hours, however long it was off.
        assert_eq!(due(&c, c.claim.started_at_ms + 49 * HOUR), Due::Expired);
        // A clock set back an hour waits at most one interval.
        let mut back = c.clone();
        back.next_at_ms += 3 * HOUR;
        assert_eq!(due(&back, c.claim.started_at_ms), Due::In(POLL_INTERVAL));
    }

    #[test]
    fn replies() {
        let now = 11 * HOUR;
        match apply(stored(), Some(ClaimReply::Token("tok".into())), now, false) {
            Outcome::Paid { origin, token } => {
                assert_eq!(
                    (origin.as_str(), token.as_str()),
                    ("https://darkp2p.com", "tok")
                );
            }
            other => panic!("{other:?}"),
        }
        let partial = |told, retry| {
            apply(
                stored(),
                Some(ClaimReply::Pending {
                    partially_paid: true,
                    retry_after: retry,
                }),
                now,
                told,
            )
        };
        match partial(false, None) {
            Outcome::Wait {
                claim,
                tell_partial,
            } => {
                assert!(tell_partial);
                assert_eq!(claim.next_at_ms, now + 5 * MIN);
            }
            other => panic!("{other:?}"),
        }
        // Told once only; a short Retry-After never asks sooner, a long one waits, up to an hour.
        for (retry, wait) in [
            (Some(Duration::from_secs(10)), 5 * MIN),
            (Some(Duration::from_secs(900)), 15 * MIN),
            (Some(Duration::from_secs(86_400)), HOUR),
        ] {
            match partial(true, retry) {
                Outcome::Wait {
                    claim,
                    tell_partial,
                } => {
                    assert!(!tell_partial);
                    assert_eq!(claim.next_at_ms, now + wait);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(
            format!("{:?}", ClaimReply::Token("secret".into())),
            "Token(***)"
        );
    }
}
