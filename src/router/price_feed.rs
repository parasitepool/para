use {
    super::*,
    crate::{generator::get_block_template, hash::price::difficulty_multiplier},
};

#[derive(Clone, Copy)]
struct PriceState {
    hash_value: HashValue,
    difficulty_multiplier: f64,
    height: u64,
}

pub(crate) struct PriceFeed {
    state: RwLock<PriceState>,
}

impl PriceFeed {
    pub(crate) fn new(
        initial_hash_value: HashValue,
        initial_difficulty_multiplier: f64,
        initial_height: u64,
    ) -> Self {
        Self {
            state: RwLock::new(PriceState {
                hash_value: initial_hash_value,
                difficulty_multiplier: initial_difficulty_multiplier,
                height: initial_height,
            }),
        }
    }

    pub(crate) fn hash_value(&self) -> HashValue {
        self.state.read().hash_value
    }

    pub(crate) fn hash_price(&self, premium_percent: f64) -> HashPrice {
        let state = *self.state.read();
        HashPrice::from_hash_value(
            state.hash_value,
            premium_percent,
            state.difficulty_multiplier,
        )
    }

    pub(crate) fn sink_snapshot(&self, premium_percent: f64) -> (HashPrice, u64) {
        let state = *self.state.read();
        (
            HashPrice::from_hash_value(state.hash_value, premium_percent, 1.0),
            state.height,
        )
    }

    #[cfg(test)]
    pub(crate) fn height(&self) -> u64 {
        self.state.read().height
    }

    #[cfg(test)]
    pub(crate) fn set_height(&self, height: u64) {
        self.state.write().height = height;
    }

    #[cfg(test)]
    pub(crate) fn set_difficulty_multiplier(&self, multiplier: f64) {
        self.state.write().difficulty_multiplier = multiplier;
    }

    pub(crate) fn difficulty_multiplier(&self) -> f64 {
        self.state.read().difficulty_multiplier
    }

    #[cfg(test)]
    pub(crate) fn set_hash_value(&self, hash_value: HashValue) {
        self.state.write().hash_value = hash_value;
    }

    pub(crate) async fn update(&self, bitcoin_client: &Arc<BitcoindClient>, settings: &Settings) {
        match get_block_template(bitcoin_client, settings).await {
            Ok(template) => {
                let hash_value = HashValue::compute(template.coinbase_value, template.bits);
                let difficulty_multiplier =
                    difficulty_multiplier(bitcoin_client, template.height).await;

                *self.state.write() = PriceState {
                    hash_value,
                    difficulty_multiplier,
                    height: template.height,
                };
            }
            Err(err) => warn!("Failed to update hash value: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_uses_initial_difficulty_multiplier() {
        let feed = PriceFeed::new(HashValue::from_sats(100), 2.0, 42);

        assert_eq!(feed.difficulty_multiplier(), 2.0);
        assert_eq!(feed.height(), 42);
        assert_eq!(feed.hash_price(5.0), HashPrice::from_sats(210));
        assert_eq!(feed.sink_snapshot(5.0), (HashPrice::from_sats(105), 42));
    }
}
