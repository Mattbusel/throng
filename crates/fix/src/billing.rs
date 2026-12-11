//! Usage metering. Only passing, pushed fixes are metered; diagnoses are free.
//!
//! The Stripe meter is a STUB: it builds the Billing Meter Event request
//! (POST /v1/billing/meter_events) so the payload can be reviewed and
//! tested, and never sends it. The key is read from the environment variable
//! named in config, only to confirm it is present; it is never logged.

use crate::config::{BillingConfig, BillingMode};
use anyhow::{anyhow, Result};
use async_trait::async_trait;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeterOutcome {
    /// Metering is off.
    Skipped,
    /// Logged only.
    Logged,
    /// Stripe stub: the request that would have been sent.
    StubBuilt(MeterRequest),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeterRequest {
    pub url: String,
    /// Form fields (no secret among them).
    pub form: Vec<(String, String)>,
    /// Idempotency key so a retried report is counted once.
    pub idempotency_key: String,
}

#[async_trait]
pub trait Meter: Send + Sync {
    /// One passing fix for `installation_id`, identified by its commit.
    async fn report_fix(&self, installation_id: u64, fix_sha: &str) -> Result<MeterOutcome>;
}

pub struct ConfiguredMeter {
    cfg: BillingConfig,
}

impl ConfiguredMeter {
    pub fn new(cfg: BillingConfig) -> ConfiguredMeter {
        ConfiguredMeter { cfg }
    }

    pub fn build_stripe_request(&self, installation_id: u64, fix_sha: &str) -> Result<MeterRequest> {
        let event = self.cfg.meter_event_name.clone().ok_or_else(|| anyhow!("billing.meter_event_name is not set"))?;
        let customer = self.cfg.customers.get(&installation_id.to_string()).cloned().ok_or_else(|| anyhow!("no Stripe customer mapped for installation {installation_id}"))?;
        Ok(MeterRequest {
            url: "https://api.stripe.com/v1/billing/meter_events".into(),
            form: vec![
                ("event_name".into(), event),
                ("payload[stripe_customer_id]".into(), customer),
                ("payload[value]".into(), "1".into()),
                ("identifier".into(), format!("throng-fix-{installation_id}-{fix_sha}")),
            ],
            idempotency_key: format!("throng-fix-{installation_id}-{fix_sha}"),
        })
    }
}

#[async_trait]
impl Meter for ConfiguredMeter {
    async fn report_fix(&self, installation_id: u64, fix_sha: &str) -> Result<MeterOutcome> {
        match self.cfg.mode {
            BillingMode::Off => Ok(MeterOutcome::Skipped),
            BillingMode::Log => {
                tracing::info!(installation_id, fix_sha, "meter: one passing fix");
                Ok(MeterOutcome::Logged)
            }
            BillingMode::Stripe => {
                let var = self.cfg.stripe_key_env.as_deref().ok_or_else(|| anyhow!("billing.stripe_key_env is not set"))?;
                if std::env::var(var).map(|v| v.is_empty()).unwrap_or(true) {
                    return Err(anyhow!("{var} is not set"));
                }
                let req = self.build_stripe_request(installation_id, fix_sha)?;
                // STUB: sending is deliberately not implemented. Wiring it
                // up needs a Stripe account, a meter and a price, which are
                // owner decisions; see crates/fix/README.md.
                tracing::warn!(installation_id, fix_sha, "stripe metering is a stub: request built, not sent");
                Ok(MeterOutcome::StubBuilt(req))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(mode: BillingMode) -> BillingConfig {
        let mut c = BillingConfig { mode, stripe_key_env: Some("THRONG_FIX_TEST_STRIPE".into()), meter_event_name: Some("throng_fix_passing".into()), ..Default::default() };
        c.customers.insert("42".into(), "cus_test123".into());
        c
    }

    #[tokio::test]
    async fn modes() {
        assert_eq!(ConfiguredMeter::new(cfg(BillingMode::Off)).report_fix(42, "abc").await.unwrap(), MeterOutcome::Skipped);
        assert_eq!(ConfiguredMeter::new(cfg(BillingMode::Log)).report_fix(42, "abc").await.unwrap(), MeterOutcome::Logged);
        let m = ConfiguredMeter::new(cfg(BillingMode::Stripe));
        std::env::remove_var("THRONG_FIX_TEST_STRIPE");
        assert!(m.report_fix(42, "abc").await.is_err(), "no key, no report");
        std::env::set_var("THRONG_FIX_TEST_STRIPE", "placeholder-not-a-key");
        let MeterOutcome::StubBuilt(r) = m.report_fix(42, "abc").await.unwrap() else { panic!() };
        assert!(r.form.contains(&("payload[stripe_customer_id]".into(), "cus_test123".into())));
        assert_eq!(r.idempotency_key, "throng-fix-42-abc");
        assert!(!format!("{r:?}").contains("placeholder-not-a-key"));
        assert!(m.report_fix(7, "abc").await.is_err(), "unmapped installation");
    }
}
