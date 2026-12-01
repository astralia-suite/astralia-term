//! Base character plus combining characters, deduplicated. Cells store
//! `COMPOSED_BASE + index`.
use super::grid::CELL_SPACER;
use std::collections::HashMap;

pub const COMPOSED_BASE: u32 = CELL_SPACER + 1;
pub const MAX_CPS: usize = 8;
pub const MAX_CHAINS: usize = 65535;

pub fn is_composed(cp: u32) -> bool {
    cp >= COMPOSED_BASE
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Chain {
    cps: [u32; MAX_CPS],
    count: u8,
}

impl Chain {
    pub fn cps(&self) -> &[u32] {
        &self.cps[..self.count as usize]
    }
}

#[derive(Default)]
pub struct ComposedTable {
    chains: Vec<Chain>,
    index: HashMap<Chain, u32>,
}

impl ComposedTable {
    pub fn clear(&mut self) {
        self.chains.clear();
        self.index.clear();
    }

    /// The cell value for `cell_cp` followed by `comb`, or 0 when the chain is
    /// full or the table is exhausted (the caller then drops `comb`).
    pub fn add(&mut self, cell_cp: u32, comb: u32) -> u32 {
        let mut chain = match self.get(cell_cp) {
            Some(prev) if prev.count as usize >= MAX_CPS => return 0,
            Some(prev) => *prev,
            None => Chain {
                cps: [cell_cp, 0, 0, 0, 0, 0, 0, 0],
                count: 1,
            },
        };
        chain.cps[chain.count as usize] = comb;
        chain.count += 1;

        if let Some(&i) = self.index.get(&chain) {
            return COMPOSED_BASE + i;
        }
        if self.chains.len() >= MAX_CHAINS {
            return 0;
        }
        let i = self.chains.len() as u32;
        self.chains.push(chain);
        self.index.insert(chain, i);
        COMPOSED_BASE + i
    }

    /// `None` if `cp` is not a composed value from this table.
    pub fn get(&self, cp: u32) -> Option<&Chain> {
        if !is_composed(cp) {
            return None;
        }
        self.chains.get((cp - COMPOSED_BASE) as usize)
    }
}
