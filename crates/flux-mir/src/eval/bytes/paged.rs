//! Byte storage for allocations too large to reserve eagerly.

use std::collections::BTreeMap;
use std::sync::Arc;

pub(super) const PAGE: usize = 4096;

#[derive(Debug, Clone)]
struct Page {
    data: [u8; PAGE],
    initialized: [bool; PAGE],
}

impl Page {
    fn new(default: Option<u8>) -> Self {
        Self {
            data: [default.unwrap_or(0); PAGE],
            initialized: [default.is_some(); PAGE],
        }
    }

    fn matches_default(&self, len: usize, default: Option<u8>) -> bool {
        self.data[..len]
            .iter()
            .all(|&byte| byte == default.unwrap_or(0))
            && self.initialized[..len]
                .iter()
                .all(|&initialized| initialized == default.is_some())
    }
}

#[derive(Debug, Clone)]
pub(super) struct Paged {
    pub(super) len: u64,
    pub(super) default: Option<u8>,
    pages: BTreeMap<u64, Arc<Page>>,
}

#[cfg(test)]
#[test]
fn bytes_match_across_page_representations() {
    let mut stored = Paged::new(PAGE as u64 + 1);
    let blank = stored.clone();
    let start = PAGE as u64 - 1;
    stored.write(start, &[6, 9], None);
    assert!(!stored.initialized(0, stored.len));
    assert!(stored.initialized(start, 2));
    assert!(!stored.matches(&blank));
    stored.fill(start, 2, None);
    assert!(stored.matches(&blank));

    let mut filled = Paged::new(3);
    filled.fill(0, 3, Some(1));
    let mut written = Paged::new(3);
    written.write(0, &[1; 3], None);
    assert!(filled.matches(&written));
    assert!(written.matches_dense(&[1; 3], &[true; 3]));
}

impl Paged {
    pub(super) fn new(len: u64) -> Self {
        Self {
            len,
            default: None,
            pages: BTreeMap::new(),
        }
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        let mut shared = 0u64;
        for (&index, page) in &self.pages {
            let len = self.page_len(index);
            match other.pages.get(&index) {
                Some(rhs)
                    if Arc::ptr_eq(page, rhs)
                        || (page.data[..len] == rhs.data[..len]
                            && page.initialized[..len] == rhs.initialized[..len]) =>
                {
                    shared += 1
                }
                Some(_) => return false,
                None if page.matches_default(len, other.default) => {}
                None => return false,
            }
        }
        if other.pages.iter().any(|(&index, page)| {
            !self.pages.contains_key(&index)
                && !page.matches_default(self.page_len(index), self.default)
        }) {
            return false;
        }
        let covered = self.pages.len() as u64 + other.pages.len() as u64 - shared;
        self.default == other.default || covered == self.len.div_ceil(PAGE as u64)
    }

    pub(super) fn matches_dense(&self, data: &[u8], initialized: &[bool]) -> bool {
        data.chunks(PAGE)
            .zip(initialized.chunks(PAGE))
            .enumerate()
            .all(|(index, (data, init))| {
                if let Some(page) = self.pages.get(&(index as u64)) {
                    page.data[..data.len()] == *data && page.initialized[..init.len()] == *init
                } else {
                    data.iter().all(|&byte| byte == self.default.unwrap_or(0))
                        && init
                            .iter()
                            .all(|&initialized| initialized == self.default.is_some())
                }
            })
    }

    fn page_len(&self, index: u64) -> usize {
        (self.len - index * PAGE as u64).min(PAGE as u64) as usize
    }

    fn for_each_mut(
        &mut self,
        mut offset: u64,
        mut len: u64,
        mut mutate: impl FnMut(&mut [u8], &mut [bool]),
    ) {
        while len != 0 {
            let index = offset / PAGE as u64;
            let start = (offset % PAGE as u64) as usize;
            let count = len.min((PAGE - start) as u64) as usize;
            let page = self
                .pages
                .entry(index)
                .or_insert_with(|| Arc::new(Page::new(self.default)));
            let page = Arc::make_mut(page);
            let at = start..start + count;
            mutate(&mut page.data[at.clone()], &mut page.initialized[at]);
            offset += count as u64;
            len -= count as u64;
        }
    }

    pub(super) fn fill(&mut self, offset: u64, len: u64, value: Option<u8>) {
        if offset == 0 && len == self.len {
            self.default = value;
            self.pages.clear();
        } else if len != 0 && value == self.default {
            // Restoring the default only touches pages already present.
            let end = offset + len;
            let first = offset / PAGE as u64;
            let last = (end - 1) / PAGE as u64;
            for (&index, page) in self.pages.range_mut(first..=last) {
                let base = index * PAGE as u64;
                let at =
                    offset.saturating_sub(base) as usize..(end - base).min(PAGE as u64) as usize;
                let page = Arc::make_mut(page);
                page.data[at.clone()].fill(value.unwrap_or(0));
                page.initialized[at].fill(value.is_some());
            }
        } else {
            self.for_each_mut(offset, len, |data, initialized| {
                data.fill(value.unwrap_or(0));
                initialized.fill(value.is_some());
            });
        }
    }

    pub(super) fn write(&mut self, offset: u64, data: &[u8], initialized: Option<&[bool]>) {
        let mut pos = 0;
        self.for_each_mut(offset, data.len() as u64, |out, init| {
            let at = pos..pos + out.len();
            out.copy_from_slice(&data[at.clone()]);
            if let Some(initialized) = initialized {
                init.copy_from_slice(&initialized[at]);
            } else {
                init.fill(true);
            }
            pos += out.len();
        });
    }

    /// Visit the parts of a range that differ from, or contain edits to, the default page.
    pub(super) fn pages(&self, offset: u64, len: u64, mut read: impl FnMut(u64, &[u8], &[bool])) {
        if len == 0 {
            return;
        }
        let end = offset + len;
        let first = offset / PAGE as u64;
        let last = (end - 1) / PAGE as u64;
        for (&index, page) in self.pages.range(first..=last) {
            let base = index * PAGE as u64;
            let start = offset.max(base);
            let at = (start - base) as usize..(end - base).min(PAGE as u64) as usize;
            read(
                start - offset,
                &page.data[at.clone()],
                &page.initialized[at],
            );
        }
    }

    pub(super) fn initialized(&self, offset: u64, len: u64) -> bool {
        let mut present = 0;
        let mut valid = true;
        self.pages(offset, len, |_, _, init| {
            present += init.len() as u64;
            valid &= init.iter().all(|&byte| byte);
        });
        valid && (self.default.is_some() || present == len)
    }

    pub(super) fn uniform(&self, offset: u64, len: u64) -> Option<u8> {
        if len == 0 {
            return Some(0);
        }
        let mut first = [0];
        self.copy_data(offset, &mut first);
        let byte = first[0];
        let mut present = 0;
        let mut uniform = true;
        self.pages(offset, len, |_, data, init| {
            present += data.len() as u64;
            uniform &= data.iter().all(|&value| value == byte) && init.iter().all(|&byte| byte);
        });
        (uniform && (self.default == Some(byte) || present == len)).then_some(byte)
    }

    pub(super) fn copy_data(&self, offset: u64, data: &mut [u8]) {
        data.fill(self.default.unwrap_or(0));
        self.pages(offset, data.len() as u64, |at, bytes, _| {
            let at = at as usize;
            data[at..at + bytes.len()].copy_from_slice(bytes);
        });
    }

    pub(super) fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub(super) fn raw_pages(&self) -> impl Iterator<Item = (u64, &[u8], &[bool])> + '_ {
        self.pages.iter().map(|(&index, page)| {
            let len = self.page_len(index);
            (index, &page.data[..len], &page.initialized[..len])
        })
    }

    pub(super) fn from_raw_pages(
        len: u64,
        default: Option<u8>,
        raw_pages: Vec<(u64, Vec<u8>, Vec<bool>)>,
    ) -> Self {
        let mut pages = BTreeMap::new();
        for (index, data, initialized) in raw_pages {
            let mut page = Page::new(default);
            page.data[..data.len()].copy_from_slice(&data);
            page.initialized[..initialized.len()].copy_from_slice(&initialized);
            pages.insert(index, Arc::new(page));
        }
        Self {
            len,
            default,
            pages,
        }
    }
}
