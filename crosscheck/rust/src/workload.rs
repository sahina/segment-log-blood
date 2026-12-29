//! The deterministic workload, as `crosscheck/README.md` defines it. `write` and `expect` share it.

/// splitmix64.
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

pub struct Params {
    pub seed: u64,
    pub records: u64,
    pub streams: u64,
    pub payload_len: usize,
    pub keyed: bool,
    pub per_submit: u64,
}

/// One record of the workload.
pub struct Generated {
    pub stream_index: u64,
    pub key: Option<Vec<u8>>,
    pub payload: Vec<u8>,
}

impl Generated {
    pub fn stream(&self) -> Vec<u8> {
        format!("stream-{}", self.stream_index).into_bytes()
    }
}

/// The records in order, numbered from 0. Record `i` gets offset `i`.
pub fn generate(params: &Params) -> impl Iterator<Item = Generated> + '_ {
    let mut rng = SplitMix64::new(params.seed);
    (0..params.records).map(move |number| {
        let stream_index = rng.next_u64() % params.streams;
        let mut payload = Vec::with_capacity(params.payload_len);
        while payload.len() < params.payload_len {
            let bytes = rng.next_u64().to_le_bytes();
            let take = bytes.len().min(params.payload_len - payload.len());
            payload.extend_from_slice(&bytes[..take]);
        }
        let key = params.keyed.then(|| format!("key-{number}").into_bytes());
        Generated {
            stream_index,
            key,
            payload,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference outputs of splitmix64 for seed 0.
    #[test]
    fn splitmix64_matches_the_reference() {
        let mut rng = SplitMix64::new(0);
        assert_eq!(rng.next_u64(), 0xe220_a839_7b1d_cdaf);
        assert_eq!(rng.next_u64(), 0x6e78_9e6a_a1b9_65f4);
        assert_eq!(rng.next_u64(), 0x06c4_5d18_8009_454f);
    }
}
