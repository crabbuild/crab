use std::{collections::BTreeMap, time::Duration};

use hmac::{Hmac, Mac};
use reqwest::{Client, Method};
use serde::Deserialize;
use sha2::Sha256;
use time::OffsetDateTime;

use super::Error;

const API: &str = "https://api.stripe.com/v1/";
const VERSION: &str = "2026-11-18.endive";
const MAX_RESPONSE: usize = 512 * 1024;

pub(super) struct Stripe {
    http: Client,
    api_key: String,
    webhook_key: String,
    pub(super) account: String,
    account_verified: tokio::sync::OnceCell<()>,
    #[cfg(test)]
    lost_reply_key: std::sync::Mutex<Option<String>>,
    #[cfg(test)]
    pub(super) interrupt_next_post: std::sync::atomic::AtomicBool,
}

#[derive(Deserialize)]
pub(super) struct Id {
    pub id: String,
}

#[derive(Deserialize)]
pub(super) struct Session {
    pub id: String,
    pub url: Option<String>,
    pub customer: String,
    pub setup_intent: Option<String>,
    pub status: String,
    pub mode: String,
    pub livemode: bool,
}

#[derive(Deserialize)]
pub(super) struct SetupIntent {
    pub customer: String,
    pub payment_method: String,
    pub status: String,
    pub livemode: bool,
}

#[derive(Deserialize)]
pub(super) struct Invoice {
    pub id: String,
    pub customer: String,
    pub status: String,
    pub created: i64,
    pub auto_advance: bool,
    pub automatically_finalizes_at: Option<i64>,
    pub collection_method: String,
    pub currency: String,
    pub subtotal: i64,
    pub total: i64,
    pub due_date: Option<i64>,
    pub next_payment_attempt: Option<i64>,
    pub livemode: bool,
    pub metadata: BTreeMap<String, String>,
    pub lines: Page<Line>,
}

impl Invoice {
    pub(super) fn next_payment(&self) -> Option<i64> {
        (self.status == "open")
            .then_some(self.due_date.or(self.next_payment_attempt))
            .flatten()
    }
}

#[derive(Deserialize)]
pub(super) struct InvoiceSnapshot {
    #[serde(flatten)]
    pub invoice: Invoice,
    pub hosted_invoice_url: Option<String>,
    payments: Page<InvoicePayment>,
}

#[derive(Deserialize)]
struct InvoicePayment {
    invoice: String,
    is_default: bool,
    status: String,
    livemode: bool,
    payment: Payment,
}

#[derive(Deserialize)]
struct Payment {
    payment_intent: Option<PaymentIntent>,
}

#[derive(Deserialize)]
struct PaymentIntent {
    customer: Option<String>,
    status: String,
    livemode: bool,
    last_payment_error: Option<serde::de::IgnoredAny>,
}

impl InvoiceSnapshot {
    pub(super) fn payment_issue(&self) -> Result<Option<&'static str>, Error> {
        if self.invoice.status != "open" {
            return Ok(None);
        }
        // Only the default payment tracks this invoice's remaining balance.
        // A new invoice can require a method before any payment was attempted.
        let Some(payment) = self
            .payments
            .data
            .iter()
            .find(|p| p.is_default && p.status == "open")
        else {
            return Ok(None);
        };
        let Some(intent) = &payment.payment.payment_intent else {
            return Ok(None);
        };
        if payment.livemode
            || intent.livemode
            || payment.invoice != self.invoice.id
            || intent.customer.as_ref() != Some(&self.invoice.customer)
        {
            return Err(Error::StripeMismatch);
        }
        Ok(match intent.status.as_str() {
            "requires_action" => Some("action_required"),
            "requires_payment_method" if intent.last_payment_error.is_some() => Some("failed"),
            _ => None,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Page<T> {
    pub data: Vec<T>,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub(super) struct Line {
    pub amount: i64,
    pub currency: String,
    pub description: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub period: LinePeriod,
    pub parent: Option<LineParent>,
}

#[derive(Deserialize)]
pub(super) struct LinePeriod {
    pub start: i64,
    pub end: i64,
}

#[derive(Deserialize)]
pub(super) struct LineParent {
    pub invoice_item_details: Option<InvoiceItemDetails>,
}

#[derive(Deserialize)]
pub(super) struct InvoiceItemDetails {
    pub invoice_item: String,
}

#[derive(Deserialize)]
pub(super) struct Event {
    pub id: String,
    pub livemode: bool,
    pub created: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: EventData,
}

#[derive(Deserialize)]
pub(super) struct EventData {
    pub object: Id,
}

impl Stripe {
    pub fn new(api_key: String, webhook_key: String, account: String) -> Result<Self, Error> {
        if !(api_key.starts_with("sk_test_") || api_key.starts_with("rk_test_"))
            || !webhook_key.starts_with("whsec_")
            || !valid_id(&account, "acct_")
        {
            return Err(Error::Config(
                "billing requires Stripe test credentials and account ID",
            ));
        }
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(Error::http)?;
        Ok(Self {
            http,
            api_key,
            webhook_key,
            account,
            account_verified: Default::default(),
            #[cfg(test)]
            lost_reply_key: Default::default(),
            #[cfg(test)]
            interrupt_next_post: Default::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn lose_reply_for(&self, key: String) {
        *self.lost_reply_key.lock().unwrap() = Some(key);
    }

    pub(super) async fn verify_account(&self) -> Result<(), Error> {
        self.account_verified
            .get_or_try_init(|| async {
                let account: Id = self.request(Method::GET, "account", None, &[]).await?;
                if account.id != self.account {
                    return Err(Error::StripeMismatch);
                }
                Ok(())
            })
            .await
            .map(|_| ())
    }

    pub async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        self.verify_account().await?;
        self.request(Method::GET, path, None, &[]).await
    }

    pub async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        key: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<T, Error> {
        self.verify_account().await?;
        #[cfg(test)]
        if self
            .interrupt_next_post
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::LostStripeReply);
        }
        self.request(Method::POST, path, key, form).await
    }

    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<T, Error> {
        let mut request = self
            .http
            .request(method.clone(), format!("{API}{path}"))
            .bearer_auth(&self.api_key)
            .header("Stripe-Version", VERSION);
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        if method == Method::POST {
            request = request.form(form);
        }
        let mut response = request.send().await.map_err(Error::http)?;
        if !response.status().is_success() {
            return Err(Error::StripeStatus(response.status().as_u16()));
        }
        #[cfg(test)]
        if let Some(key) = key {
            let mut fault = self.lost_reply_key.lock().unwrap();
            if fault.as_deref() == Some(key) {
                *fault = None;
                return Err(Error::LostStripeReply);
            }
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Error::http)? {
            if chunk.len() > MAX_RESPONSE - body.len() {
                return Err(Error::StripeMismatch);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(Error::StripeResponse)
    }

    pub fn event(&self, header: &str, body: &[u8]) -> Result<Event, Error> {
        let timestamp = header
            .split(',')
            .find_map(|part| part.strip_prefix("t="))
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|timestamp| {
                OffsetDateTime::now_utc()
                    .unix_timestamp()
                    .abs_diff(*timestamp)
                    <= 300
            })
            .ok_or(Error::InvalidSignature)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(self.webhook_key.as_bytes())
            .map_err(|_| Error::InvalidSignature)?;
        mac.update(timestamp.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        let verified = header
            .split(',')
            .filter_map(|part| part.strip_prefix("v1="))
            .filter_map(decode_digest)
            .any(|signature| mac.clone().verify_slice(&signature).is_ok());
        if !verified {
            return Err(Error::InvalidSignature);
        }
        let event: Event = serde_json::from_slice(body).map_err(Error::StripeResponse)?;
        if event.livemode || !valid_id(&event.id, "evt_") {
            return Err(Error::StripeMismatch);
        }
        Ok(event)
    }
}

pub(super) fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 128
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

fn decode_digest(input: &str) -> Option<[u8; 32]> {
    if input.len() != 64 || !input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut output = [0; 32];
    for (index, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&input[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn webhook_signature_covers_the_original_body_and_rejects_live_mode() {
        let stripe = Stripe::new(
            "rk_test_fixture".to_owned(),
            "whsec_fixture".to_owned(),
            "acct_fixture".to_owned(),
        )
        .unwrap();
        let signed = |body: &[u8]| {
            let timestamp = OffsetDateTime::now_utc().unix_timestamp();
            let mut mac = Hmac::<Sha256>::new_from_slice(b"whsec_fixture").unwrap();
            mac.update(format!("{timestamp}.").as_bytes());
            mac.update(body);
            let mut header = format!("t={timestamp},v1=");
            for byte in mac.finalize().into_bytes() {
                write!(&mut header, "{byte:02x}").unwrap();
            }
            header
        };
        let body = br#"{"id":"evt_fixture","livemode":false,"created":1,"type":"invoice.paid","data":{"object":{"id":"in_fixture"}}}"#;
        let signature = signed(body);
        assert_eq!(stripe.event(&signature, body).unwrap().id, "evt_fixture");
        assert!(matches!(
            stripe.event(&signature, b"{}"),
            Err(Error::InvalidSignature)
        ));
        let live = br#"{"id":"evt_fixture","livemode":true,"created":1,"type":"invoice.paid","data":{"object":{"id":"in_fixture"}}}"#;
        assert!(matches!(
            stripe.event(&signed(live), live),
            Err(Error::StripeMismatch)
        ));
    }
}
