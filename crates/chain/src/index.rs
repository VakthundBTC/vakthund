//! Every header entry and the active chain in memory (`docs/modules/chain/README.md`, "State").
//! Writes update the store first and then the index, so the index never gets ahead of the store.

use std::collections::HashMap;

use bitcoin::BlockHash;
use interfaces::chain::HeaderEntry;
use store::{Store, StoreError};

use crate::tables::{Active, ActiveEntry, Headers};

#[expect(dead_code, reason = "read by the handlers in the next steps")]
pub struct Index {
    headers: HashMap<BlockHash, HeaderEntry>,
    /// Heights 0 to the tip with no gaps, so the position is the height.
    active: Vec<ActiveEntry>,
}

impl Index {
    pub fn load(store: &Store) -> Result<Self, StoreError> {
        let headers = store.load_all::<Headers>()?.into_iter().collect();
        let active = store
            .load_all::<Active>()?
            .into_iter()
            .map(|(_, entry)| entry)
            .collect();
        Ok(Self { headers, active })
    }
}
