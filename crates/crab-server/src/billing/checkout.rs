//! Stripe consent and reconciliation persist only in the billing Cell.
use uuid::Uuid;

use super::{
    Error, RECOVERY_SECONDS, now,
    stripe::{Id, Session, SetupIntent, Stripe, valid_id},
    write,
};
use crate::{
    cells::{
        Address, CellClient,
        billing::checkout::{self, Change, Setup},
    },
    server::Server,
};

pub(super) struct Checkout<'a> {
    pub cells: &'a CellClient,
    pub stripe: &'a Stripe,
}

impl Checkout<'_> {
    pub(super) async fn change(
        &self,
        organization: Uuid,
        attempt: Uuid,
        change: Change,
    ) -> Result<Setup, Error> {
        write::<checkout::Apply>(self.cells, (organization, attempt, change))
            .await?
            .output
            .ok_or(Error::Conflict)
    }

    pub(super) async fn begin(&self, organization: Uuid, actor: Uuid) -> Result<Setup, Error> {
        self.change(organization, Uuid::now_v7(), Change::Begin { actor })
            .await
    }

    pub(super) async fn session(
        &self,
        mut account: Setup,
        return_url: &str,
    ) -> Result<(String, String), Error> {
        let organization = account.organization;
        if let Some(existing) = &account.session {
            let session: Session = self
                .stripe
                .get(&format!("checkout/sessions/{existing}"))
                .await?;
            if session.id != *existing
                || session.livemode
                || session.mode != "setup"
                || account.customer.as_deref() != Some(session.customer.as_str())
            {
                return Err(Error::StripeMismatch);
            }
            match session.status.as_str() {
                "open" => {
                    return Ok((session.id, session.url.ok_or(Error::StripeMismatch)?));
                }
                "expired" => {}
                _ => return Err(Error::Conflict),
            }
            // Stripe confirmed that the old session can no longer accept consent.
            // Compare the previous session so parallel retries share one new attempt.
            account = self
                .change(
                    organization,
                    account.attempt,
                    Change::Replace {
                        expired: existing.clone(),
                        next: Uuid::now_v7(),
                    },
                )
                .await?;
        }
        if now().saturating_sub(account.created) >= RECOVERY_SECONDS {
            return Err(Error::Reconcile);
        }
        let customer = if let Some(customer) = account.customer {
            customer
        } else {
            let customer: Id = self
                .stripe
                .post(
                    "customers",
                    Some(&format!("crab-customer-{organization}")),
                    &[("metadata[crab_organization]", &organization.to_string())],
                )
                .await?;
            if !valid_id(&customer.id, "cus_") {
                return Err(Error::StripeMismatch);
            }
            self.change(
                organization,
                account.attempt,
                Change::Customer(customer.id.clone()),
            )
            .await?;
            customer.id
        };
        let session: Session = self
            .stripe
            .post(
                "checkout/sessions",
                Some(&format!("crab-checkout-{}", account.attempt)),
                &[
                    ("mode", "setup"),
                    ("currency", "usd"),
                    ("allowed_payment_method_types[]", "card"),
                    ("customer", &customer),
                    ("success_url", return_url),
                    ("cancel_url", return_url),
                    ("metadata[crab_attempt]", &account.attempt.to_string()),
                ],
            )
            .await?;
        if session.livemode
            || session.customer != customer
            || session.mode != "setup"
            || session.status != "open"
            || !valid_id(&session.id, "cs_test_")
        {
            return Err(Error::StripeMismatch);
        }
        self.change(
            organization,
            account.attempt,
            Change::Session {
                customer,
                session: session.id.clone(),
            },
        )
        .await?;
        Ok((session.id, session.url.ok_or(Error::StripeMismatch)?))
    }

    pub(super) async fn complete(
        &self,
        server: &Server,
        session_id: &str,
    ) -> Result<Option<Uuid>, Error> {
        let Some(account) = self
            .cells
            .query::<checkout::BySession>(Address::Billing, None, session_id.to_owned())
            .await?
            .output
        else {
            // The same Stripe account can have unrelated test activity.
            return Ok(None);
        };
        let organization = account.organization;
        if account.ready {
            return Ok(Some(organization));
        }
        let customer = account.customer.ok_or(Error::StripeMismatch)?;
        let session: Session = self
            .stripe
            .get(&format!("checkout/sessions/{session_id}"))
            .await?;
        if session.id != session_id
            || session.livemode
            || session.mode != "setup"
            || session.customer != customer
        {
            return Err(Error::StripeMismatch);
        }
        match session.status.as_str() {
            "open" => return Ok(None),
            "expired" => {
                self.change(
                    organization,
                    account.attempt,
                    Change::Expired(session_id.to_owned()),
                )
                .await?;
                return Ok(None);
            }
            "complete" => {}
            _ => return Err(Error::StripeMismatch),
        }
        let setup = session
            .setup_intent
            .filter(|id| valid_id(id, "seti_"))
            .ok_or(Error::StripeMismatch)?;
        let intent: SetupIntent = self.stripe.get(&format!("setup_intents/{setup}")).await?;
        if intent.livemode
            || intent.status != "succeeded"
            || intent.customer != customer
            || !valid_id(&intent.payment_method, "pm_")
        {
            return Err(Error::StripeMismatch);
        }
        if !super::activation::setup_owner(server, organization, account.actor).await? {
            return Err(Error::Conflict);
        }
        let updated: Id = self
            .stripe
            .post(
                &format!("customers/{customer}"),
                Some(&format!("crab-payment-method-{}", account.attempt)),
                &[(
                    "invoice_settings[default_payment_method]",
                    &intent.payment_method,
                )],
            )
            .await?;
        if updated.id != customer {
            return Err(Error::StripeMismatch);
        }
        self.change(
            organization,
            account.attempt,
            Change::Confirm {
                customer,
                session: session_id.to_owned(),
            },
        )
        .await?;
        Ok(Some(organization))
    }
}
