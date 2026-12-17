//! Keep subscription churn from starving EVENT publishes on the same socket.
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};
use nostr_sdk::prelude::ClientMessage;
use relay_builder::nostr_middleware::{InboundContext, InboundProcessor, NostrMiddleware};
use std::sync::Arc;

#[derive(Clone)]
pub struct ConnectionBudget {
    global: Arc<DefaultDirectRateLimiter>,
    sockets: Arc<DefaultKeyedRateLimiter<(String, bool)>>,
}

impl ConnectionBudget {
    pub fn new(per_class: Quota, global: Quota) -> Self {
        Self {
            global: Arc::new(RateLimiter::direct(global)),
            sockets: Arc::new(RateLimiter::keyed(per_class)),
        }
    }

    pub fn prune(&self) {
        self.sockets.retain_recent();
        self.sockets.shrink_to_fit();
    }

    fn check(&self, id: String, publish: bool) -> Result<(), relay_builder::Error> {
        if self.global.check().is_err() {
            metrics::counter!("refusals_total", "reason" => "global_rate").increment(1);
            return Err(relay_builder::Error::restricted("global rate limit exceeded"));
        }
        if self.sockets.check_key(&(id, publish)).is_err() {
            let reason = if publish { "publish_rate" } else { "control_rate" };
            metrics::counter!("refusals_total", "reason" => reason).increment(1);
            return Err(relay_builder::Error::restricted("connection rate limit exceeded"));
        }
        Ok(())
    }
}

impl NostrMiddleware<()> for ConnectionBudget {
    async fn process_inbound<Next: InboundProcessor<()>>(
        &self,
        ctx: InboundContext<'_, (), Next>,
    ) -> Result<(), anyhow::Error> {
        let publish = matches!(&ctx.message, Some(ClientMessage::Event(_)));
        self.check(ctx.connection_id.to_string(), publish)?;
        ctx.next().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_socket_budgets_share_the_global_ceiling() {
        let budget = ConnectionBudget::new(
            Quota::per_minute(1.try_into().unwrap()),
            Quota::per_minute(4.try_into().unwrap()),
        );
        assert!(budget.check("a".into(), false).is_ok());
        assert!(budget.check("a".into(), false).is_err());
        assert!(budget.check("a".into(), true).is_ok());
        assert!(budget.check("a".into(), true).is_err());
        assert!(budget.check("b".into(), true).is_err());
    }
}
