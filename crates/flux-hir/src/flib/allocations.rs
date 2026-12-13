//! Safe, typed allocation caches. Process pointer keys never enter the wire format.

use std::any::Any;
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;

use super::{Decoder, Encoder, Error, MAX_NESTING_DEPTH, MAX_RECORD_LENGTH};

pub(super) type AllocationKey = (u8, usize);
type ErasedOwner = Box<dyn Any + Send + Sync>;

#[derive(Debug)]
enum WireState {
    Unassigned,
    Pending(u32),
    Complete(u32),
}

pub(super) struct AllocationMemo {
    owner: ErasedOwner,
    depth: Option<u32>,
    wire: WireState,
}
impl fmt::Debug for AllocationMemo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllocationMemo")
            .field("depth", &self.depth)
            .field("wire", &self.wire)
            .finish()
    }
}

pub(super) enum DecodedAllocation {
    Pending {
        domain: u8,
    },
    Complete {
        domain: u8,
        owner: ErasedOwner,
        depth: u32,
    },
}
impl fmt::Debug for DecodedAllocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending { domain } => f
                .debug_struct("PendingAllocation")
                .field("domain", domain)
                .finish(),
            Self::Complete { domain, depth, .. } => f
                .debug_struct("CompleteAllocation")
                .field("domain", domain)
                .field("depth", depth)
                .finish(),
        }
    }
}

fn validate_depth(depth: u32) -> Result<(), Error> {
    if depth == 0 || depth > MAX_NESTING_DEPTH {
        Err(Error("allocation semantic nesting limit exceeded"))
    } else {
        Ok(())
    }
}
fn retain<T: Clone + Send + Sync + 'static>(
    memo: &mut BTreeMap<AllocationKey, AllocationMemo>,
    key: AllocationKey,
    owner: T,
) -> Result<&mut AllocationMemo, Error> {
    let full = memo.len() >= MAX_RECORD_LENGTH;
    let entry = match memo.entry(key) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            if full {
                return Err(Error("allocation table limit exceeded"));
            }
            entry.insert(AllocationMemo {
                owner: Box::new(owner),
                depth: None,
                wire: WireState::Unassigned,
            })
        }
    };
    if entry.owner.as_ref().downcast_ref::<T>().is_none() {
        return Err(Error("allocation cache type mismatch"));
    }
    Ok(entry)
}
fn set_depth(entry: &mut AllocationMemo, depth: u32) -> Result<(), Error> {
    validate_depth(depth)?;
    if entry.depth.is_some_and(|old| old != depth) {
        return Err(Error("inconsistent allocation semantic depth"));
    }
    entry.depth = Some(depth);
    Ok(())
}

// Compact definitions can expand far beyond their on-disk size. Charge
// only new definitions, not references to allocations already counted.
// A packed writer can fall back to ordinary records. Its budget must not
// consume capacity reserved for legacy byte arrays with no ordinary encoding.
enum Expansion {
    LargeByteArray,
    IntegerTable,
}

fn charge_expansion(total: &mut usize, count: usize, element_size: usize) -> Result<(), Error> {
    const MAX_EXPANDED_BYTES: usize = 256 * 1024 * 1024;
    *total = count
        .checked_mul(element_size)
        .and_then(|bytes| total.checked_add(bytes))
        .filter(|&bytes| bytes <= MAX_EXPANDED_BYTES)
        .ok_or(Error("expanded metadata allocation limit exceeded"))?;
    Ok(())
}

#[test]
fn independent_records_share_the_parent_expansion_limit() {
    let mut parent = Decoder::new(&[]);
    parent
        .charge_allocation_expansion(1, (256 << 20) - 2)
        .unwrap();
    let shared = parent.share_allocation_budget();
    let mut first = Decoder::new(&[]).with_allocation_budget(shared.clone());
    let mut second = Decoder::new(&[]).with_allocation_budget(shared);
    first.charge_allocation_expansion(1, 1).unwrap();
    second.charge_allocation_expansion(1, 1).unwrap();
    assert!(parent.charge_allocation_expansion(1, 1).is_err());
    first
        .charge_integer_table_expansion(1, (256 << 20) - 1)
        .unwrap();
    second.charge_integer_table_expansion(1, 1).unwrap();
    assert!(parent.charge_integer_table_expansion(1, 1).is_err());
}

#[test]
fn forked_import_limits_keep_prior_charges_and_separate_consumers() {
    const LIMIT: usize = 256 << 20;
    let mut original = Decoder::new(&[]);
    original.charge_allocation_expansion(1, LIMIT - 2).unwrap();
    let shared = original.share_allocation_budget();
    let mut copies = super::AllocationBudget::forked_copies();
    let mut functions = Decoder::new(&[]).with_allocation_budget(copies(&shared));
    let mut values = Decoder::new(&[]).with_allocation_budget(copies(&shared));
    functions.charge_allocation_expansion(1, 1).unwrap();
    values.charge_allocation_expansion(1, 1).unwrap();
    assert!(functions.charge_allocation_expansion(1, 1).is_err());
    original.charge_allocation_expansion(1, 2).unwrap();
}

#[test]
fn copied_records_charge_the_same_expansion_budget() {
    const LIMIT: usize = 256 << 20;
    let mut original = Encoder::new();
    let group = original
        .record_group(|row| {
            row.charge_allocation_expansion(1, LIMIT - 1)?;
            row.charge_integer_table_expansion(1, LIMIT - 1)
        })
        .unwrap();
    let bytes = original.into_bytes();
    let mut current = Encoder::new();
    current.copy_record_group(&bytes, &group).unwrap();
    assert!(current.charge_allocation_expansion(1, 2).is_err());
    assert!(current.charge_integer_table_expansion(1, 2).is_err());
    assert_eq!(current.into_bytes(), bytes);

    let mut full = Encoder::new();
    full.charge_allocation_expansion(1, 2).unwrap();
    assert!(full.copy_record_group(&bytes, &group).is_err());
}

impl Encoder {
    pub fn charge_allocation_expansion(&mut self, count: usize, size: usize) -> Result<(), Error> {
        charge_expansion(
            &mut self.expanded_allocation_bytes[Expansion::LargeByteArray as usize],
            count,
            size,
        )
    }

    pub fn charge_integer_table_expansion(
        &mut self,
        count: usize,
        size: usize,
    ) -> Result<(), Error> {
        charge_expansion(
            &mut self.expanded_allocation_bytes[Expansion::IntegerTable as usize],
            count,
            size,
        )
    }

    /// Holds an allocation owner so its pointer key cannot be recycled during encoding.
    /// `raw` identifies the allocation retained by `owner`; it is never serialized.
    pub fn retain_allocation<T: Clone + Send + Sync + 'static>(
        &mut self,
        domain: u8,
        raw: usize,
        owner: T,
    ) -> Result<(), Error> {
        retain(&mut self.allocations, (domain, raw), owner)?;
        Ok(())
    }
    /// Finds a completed wire slot; an in-progress allocation is an invalid cycle.
    pub fn allocation_reference(
        &self,
        domain: u8,
        raw: usize,
    ) -> Result<Option<(u32, u32)>, Error> {
        let Some(entry) = self.allocations.get(&(domain, raw)) else {
            return Ok(None);
        };
        match entry.wire {
            WireState::Unassigned => Ok(None),
            WireState::Pending(_) => Err(Error("recursive allocation metadata")),
            WireState::Complete(wire) => Ok(Some((
                wire,
                entry
                    .depth
                    .ok_or(Error("missing allocation semantic depth"))?,
            ))),
        }
    }
    /// Reserves a sequential wire slot while retaining the owning Arc clone.
    pub fn reserve_allocation<T: Clone + Send + Sync + 'static>(
        &mut self,
        domain: u8,
        raw: usize,
        owner: T,
    ) -> Result<u32, Error> {
        let entry = retain(&mut self.allocations, (domain, raw), owner)?;
        if !matches!(entry.wire, WireState::Unassigned) {
            return Err(Error("duplicate allocation definition"));
        }
        if self.next_allocation as usize >= MAX_RECORD_LENGTH {
            return Err(Error("allocation table limit exceeded"));
        }
        let wire = self.next_allocation;
        self.next_allocation += 1;
        entry.wire = WireState::Pending(wire);
        Ok(wire)
    }
    /// Publishes a fully encoded allocation after its descendants validate.
    pub fn complete_allocation(&mut self, domain: u8, raw: usize, depth: u32) -> Result<(), Error> {
        let entry = self
            .allocations
            .get_mut(&(domain, raw))
            .ok_or(Error("unreserved allocation definition"))?;
        let wire = match entry.wire {
            WireState::Pending(wire) => wire,
            _ => return Err(Error("unreserved allocation completion")),
        };
        set_depth(entry, depth)?;
        entry.wire = WireState::Complete(wire);
        Ok(())
    }
    /// Returns memoized depth independently of wire-slot assignment.
    pub fn allocation_depth(&self, domain: u8, raw: usize) -> Option<u32> {
        self.allocations
            .get(&(domain, raw))
            .and_then(|entry| entry.depth)
    }
    /// Memoizes a source allocation's depth and retains its owner before encoding.
    pub fn set_allocation_depth<T: Clone + Send + Sync + 'static>(
        &mut self,
        domain: u8,
        raw: usize,
        owner: T,
        depth: u32,
    ) -> Result<(), Error> {
        validate_depth(depth)?;
        set_depth(retain(&mut self.allocations, (domain, raw), owner)?, depth)
    }
}

impl Decoder<'_> {
    pub fn charge_allocation_expansion(&mut self, count: usize, size: usize) -> Result<(), Error> {
        self.charge_shared_expansion(Expansion::LargeByteArray, count, size)
    }

    pub fn charge_integer_table_expansion(
        &mut self,
        count: usize,
        size: usize,
    ) -> Result<(), Error> {
        self.charge_shared_expansion(Expansion::IntegerTable, count, size)
    }

    fn charge_shared_expansion(
        &mut self,
        expansion: Expansion,
        count: usize,
        size: usize,
    ) -> Result<(), Error> {
        let slot = expansion as usize;
        if let Some(budget) = &self.shared_allocation_budget {
            use std::sync::atomic::Ordering::Relaxed;
            let bytes = &budget.0[slot];
            let mut current = bytes.load(Relaxed);
            loop {
                let mut updated = current;
                charge_expansion(&mut updated, count, size)?;
                match bytes.compare_exchange_weak(current, updated, Relaxed, Relaxed) {
                    Ok(_) => return Ok(()),
                    Err(observed) => current = observed,
                }
            }
        }
        charge_expansion(&mut self.expanded_allocation_bytes[slot], count, size)
    }

    /// Reserves the next allocation slot before reading its payload.
    pub fn reserve_allocation(&mut self, domain: u8, wire: u32) -> Result<(), Error> {
        if self.allocations.len() >= MAX_RECORD_LENGTH {
            return Err(Error("allocation table limit exceeded"));
        }
        if wire as usize != self.allocations.len() {
            return Err(Error("invalid allocation definition slot"));
        }
        self.allocations.push(DecodedAllocation::Pending { domain });
        Ok(())
    }
    /// Stores a safe typed owner only after the allocation and its depth validate.
    pub fn complete_allocation<T: Clone + Send + Sync + 'static>(
        &mut self,
        domain: u8,
        wire: u32,
        owner: T,
        depth: u32,
    ) -> Result<(), Error> {
        validate_depth(depth)?;
        let entry = self
            .allocations
            .get_mut(wire as usize)
            .ok_or(Error("unreserved allocation definition"))?;
        match entry {
            DecodedAllocation::Pending { domain: expected } if *expected == domain => {}
            DecodedAllocation::Pending { .. } => return Err(Error("allocation domain mismatch")),
            DecodedAllocation::Complete { .. } => {
                return Err(Error("duplicate allocation completion"));
            }
        }
        *entry = DecodedAllocation::Complete {
            domain,
            owner: Box::new(owner),
            depth,
        };
        Ok(())
    }
    /// Clones an already validated typed owner, preserving Arc allocation identity.
    pub fn allocation_reference<T: Clone + Send + Sync + 'static>(
        &self,
        domain: u8,
        wire: u32,
    ) -> Result<(T, u32), Error> {
        let entry = self
            .allocations
            .get(wire as usize)
            .ok_or(Error("unresolved allocation reference"))?;
        match entry {
            DecodedAllocation::Complete {
                domain: expected,
                owner,
                depth,
            } if *expected == domain => {
                let value = owner
                    .as_ref()
                    .downcast_ref::<T>()
                    .ok_or(Error("allocation cache type mismatch"))?;
                Ok((value.clone(), *depth))
            }
            DecodedAllocation::Complete { .. } => Err(Error("allocation domain mismatch")),
            DecodedAllocation::Pending { .. } => Err(Error("unresolved allocation reference")),
        }
    }
    /// Returns memoized depth of an Arc-backed decoded value.
    pub fn allocation_depth(&self, domain: u8, raw: usize) -> Option<u32> {
        self.allocation_memo
            .get(&(domain, raw))
            .and_then(|entry| entry.depth)
    }
    /// Retains a decoded owner and its depth for parent-depth computation.
    pub fn set_allocation_depth<T: Clone + Send + Sync + 'static>(
        &mut self,
        domain: u8,
        raw: usize,
        owner: T,
        depth: u32,
    ) -> Result<(), Error> {
        validate_depth(depth)?;
        set_depth(
            retain(&mut self.allocation_memo, (domain, raw), owner)?,
            depth,
        )
    }
}
