//! G-Set + Tombstone CRDT for *Light Up The Town*'s `Save_User.Coins` / `SpentCoins` wallet.
//!
//! `Available = Collected \ Spent`, where tombstones (`spent`) always take precedence over `collected`.
//! Shop purchases are Host-serialized via `authorize_purchase` to prevent concurrent overspending.

use crate::messages::{PurchaseDenyReason, PurchaseKind};
use crate::{is_valid_clothing_asset_path, is_valid_decoration_style_path, Guid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Shared 2..N co-op coin wallet matching `Save_User_C.Coins` and `Save_User_C.SpentCoins`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinLedgerCrdt {
    /// All coin GUIDs known to have been picked up (monotonic grow-only set).
    collected: BTreeSet<Guid>,
    /// All coin GUIDs permanently consumed by shop purchases (monotonic tombstone set).
    spent: BTreeSet<Guid>,
}

impl CoinLedgerCrdt {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds the CRDT from `Save_User_C.Coins` and `Save_User_C.SpentCoins`.
    /// Note that `collected` includes `spent` so tombstones strictly dominate on merge.
    pub fn from_save_arrays(coins: &[Guid], spent_coins: &[Guid]) -> Self {
        let mut ledger = Self::new();
        for &g in coins {
            if !g.is_zero() {
                ledger.collected.insert(g);
            }
        }
        for &g in spent_coins {
            if !g.is_zero() {
                ledger.collected.insert(g);
                ledger.spent.insert(g);
            }
        }
        ledger
    }

    /// Records a world `BP_Coin_C` pickup. Returns `true` iff this coin is newly available.
    pub fn collect(&mut self, guid: Guid) -> bool {
        if guid.is_zero() || self.spent.contains(&guid) {
            return false;
        }
        self.collected.insert(guid)
    }

    /// Returns the live spendable balance (`|Collected \ Spent|`).
    pub fn balance(&self) -> usize {
        self.collected.difference(&self.spent).count()
    }

    /// Returns the canonical `Save_User_C.Coins` array (`Collected \ Spent`).
    pub fn available_coins(&self) -> Vec<Guid> {
        self.collected.difference(&self.spent).copied().collect()
    }

    /// Returns the canonical `Save_User_C.SpentCoins` array.
    pub fn spent_coins(&self) -> Vec<Guid> {
        self.spent.iter().copied().collect()
    }

    /// Returns all collected coin GUIDs (including spent) for full-state sync.
    pub fn all_collected(&self) -> Vec<Guid> {
        self.collected.iter().copied().collect()
    }

    /// True if the world `BP_Coin_C` actor with `guid` must be hidden (collected or spent).
    pub fn is_world_coin_hidden(&self, guid: &Guid) -> bool {
        self.collected.contains(guid) || self.spent.contains(guid)
    }

    /// Associative, commutative, idempotent CRDT join: tombstones always dominate.
    pub fn merge(&mut self, other: &Self) {
        self.collected.extend(other.collected.iter().copied());
        self.spent.extend(other.spent.iter().copied());
        self.collected.extend(self.spent.iter().copied());
    }

    /// Applies a `CoinLedgerSync` payload from a peer/host.
    pub fn merge_slices(&mut self, collected: &[Guid], spent: &[Guid]) {
        for &g in collected {
            if !g.is_zero() {
                self.collected.insert(g);
            }
        }
        for &g in spent {
            if !g.is_zero() {
                self.spent.insert(g);
                self.collected.insert(g);
            }
        }
    }

    /// Host-authoritative purchase arbitration: validates path, ownership, and balance,
    /// deterministically pops `cost` available `CoinGUID`s into `spent`, and returns them.
    pub fn authorize_purchase(
        &mut self,
        item_asset_path: &str,
        kind: PurchaseKind,
        cost: usize,
        already_owned: bool,
    ) -> Result<Vec<Guid>, PurchaseDenyReason> {
        let valid_path = match kind {
            PurchaseKind::Decoration => is_valid_decoration_style_path(item_asset_path),
            PurchaseKind::Clothing => is_valid_clothing_asset_path(item_asset_path),
        };
        if !valid_path {
            return Err(PurchaseDenyReason::InvalidAssetPath);
        }
        if already_owned {
            return Err(PurchaseDenyReason::AlreadyOwned);
        }
        if self.balance() < cost {
            return Err(PurchaseDenyReason::InsufficientCoins);
        }
        let chosen: Vec<Guid> = self
            .collected
            .difference(&self.spent)
            .take(cost)
            .copied()
            .collect();
        for &g in &chosen {
            self.spent.insert(g);
        }
        Ok(chosen)
    }

    /// Guest/Host commit handler for `PurchaseCommit`: permanently tombstones `spent_guids`.
    pub fn apply_spent_commit(&mut self, spent_guids: &[Guid]) {
        for &g in spent_guids {
            if !g.is_zero() {
                self.collected.insert(g);
                self.spent.insert(g);
            }
        }
    }
}
