//! The staged built-in suite's function bodies, decoded when first needed.
//!
//! A program uses a few hundred of the suite's functions. Each one has its own
//! record, and the facts that a compilation needs about all of them are stored
//! beside the records.

use super::{decode_function_body, encode_stripped_body};
use crate::drop_parameters::{self, DropTable, FileDropParameters};
use crate::{Body, FileMir, PanicStrategy};
use flux_hir::flib::{Decode, Decoder, Encode, Encoder, Error, IdMap};
use flux_hir::{FunctionId, ItemTree};
use flux_ty::{ClosureOwner, Signatures, Ty};
use rustc_hash::{FxHashMap, FxHashSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// Rows of every built-in function, in one flat array.
#[derive(Debug)]
struct Rows {
    /// Where each function's row ends, which is where the next one starts.
    ends: Vec<u32>,
}

impl Rows {
    fn decode(d: &mut Decoder<'_>, functions: usize, length: usize) -> Result<Self, Error> {
        let ends = words(d, functions)?;
        if !ends.is_sorted() || ends.last().map_or(0, |&end| end as usize) != length {
            return Err(Error::new("invalid built-in function index"));
        }
        Ok(Self { ends })
    }

    fn range(&self, id: FunctionId) -> std::ops::Range<usize> {
        let Some(&end) = self.ends.get(id.index()) else {
            return 0..0;
        };
        let start = id.index().checked_sub(1).map_or(0, |i| self.ends[i]);
        start as usize..end as usize
    }
}

/// The function bodies of a staged suite.
#[derive(Debug)]
pub struct StagedFunctions {
    archive: Arc<Vec<u8>>,
    records: Range<usize>,
    index: Rows,
    ids: IdMap,
    bodies: Vec<OnceLock<Result<Box<Body>, Error>>>,
    callees: Vec<u32>,
    callee_index: Rows,
    facts: Facts,
}

/// What else a compilation needs to know about a suite's functions.
#[derive(Debug)]
enum Facts {
    Own {
        coroutines: Vec<FunctionId>,
        drops: Vec<u8>,
        drop_table: OnceLock<Result<DropTable, Error>>,
    },
    /// This table holds the functions that inlining changed. For the others,
    /// and for what inlining cannot change, it refers to the table of all
    /// functions as written.
    Written(Arc<StagedFunctions>),
}

impl StagedFunctions {
    /// Reads the table's rows, and no body. The records stay in `archive`
    /// where they are part of it. `written` is the table this one changes.
    fn decode(
        d: &mut Decoder<'_>,
        functions: usize,
        archive: Option<&Arc<Vec<u8>>>,
        written: Option<&Arc<StagedFunctions>>,
    ) -> Result<Self, Error> {
        let records = d.blob()?;
        let index = Rows::decode(d, functions, records.len())?;
        let count = d.length()?;
        let callees = words(d, count)?;
        if callees.iter().any(|&callee| callee as usize >= functions) {
            return Err(Error::new("invalid built-in function callee"));
        }
        let callee_index = Rows::decode(d, functions, count)?;
        let facts = match written {
            Some(written) => Facts::Written(Arc::clone(written)),
            None => Facts::Own {
                coroutines: Vec::decode(d)?,
                drops: d.blob()?.to_vec(),
                drop_table: OnceLock::new(),
            },
        };
        let shared = archive.and_then(|archive| {
            // Retain the allocation only when it owns the slice we just decoded.
            let start = records
                .as_ptr()
                .addr()
                .checked_sub(archive.as_ptr().addr())?;
            let end = start.checked_add(records.len())?;
            std::ptr::eq(records, archive.get(start..end)?).then(|| (archive.clone(), start..end))
        });
        let (archive, records) =
            shared.unwrap_or_else(|| (Arc::new(records.to_vec()), 0..records.len()));
        Ok(Self {
            archive,
            records,
            index,
            ids: d.ids.clone(),
            bodies: (0..functions).map(|_| OnceLock::new()).collect(),
            callees,
            callee_index,
            facts,
        })
    }

    fn record(&self, id: FunctionId) -> Option<&[u8]> {
        let range = self.index.range(id);
        (!range.is_empty()).then(|| &self.archive[self.records.clone()][range])
    }

    /// The table with `id`: this one, or the one it changes.
    fn holder(&self, id: FunctionId) -> &StagedFunctions {
        match &self.facts {
            Facts::Written(written) if self.index.range(id).is_empty() => written,
            _ => self,
        }
    }

    pub(crate) fn contains(&self, id: FunctionId) -> bool {
        self.holder(id).record(id).is_some()
    }

    pub(crate) fn body(&self, id: FunctionId) -> Result<Option<&Body>, Error> {
        let table = self.holder(id);
        let Some(record) = table.record(id) else {
            return Ok(None);
        };
        // Staging checked these exact bytes, so only their structure is read here.
        let body = table.bodies[id.index()].get_or_init(|| {
            let mut d = Decoder::with_ids(record, table.ids.clone());
            let _length = u32::decode(&mut d)?;
            let body = Body::decode(&mut d)?;
            d.finish()?;
            Ok(Box::new(body))
        });
        match body {
            Ok(body) => Ok(Some(body)),
            Err(error) => Err(error.clone()),
        }
    }

    /// The functions that `id`'s body and its closures name.
    pub(crate) fn callees(&self, id: FunctionId) -> impl Iterator<Item = FunctionId> {
        let table = self.holder(id);
        table.callees[table.callee_index.range(id)]
            .iter()
            .map(|&callee| FunctionId::from_raw(callee))
    }

    /// The functions that construct a private coroutine.
    pub(crate) fn coroutines(&self) -> &[FunctionId] {
        match &self.facts {
            Facts::Own { coroutines, .. } => coroutines,
            Facts::Written(written) => written.coroutines(),
        }
    }

    pub(crate) fn drop_parameters(&self) -> Option<&DropTable> {
        let (drops, table) = match &self.facts {
            Facts::Own {
                drops, drop_table, ..
            } => (drops, drop_table),
            Facts::Written(written) => return written.drop_parameters(),
        };
        table
            .get_or_init(|| {
                let mut d = Decoder::with_ids(drops, self.ids.clone());
                let table = drop_parameters::decode(&mut d)?;
                d.finish()?;
                Ok(table)
            })
            .as_ref()
            .ok()
    }

    pub(crate) fn error(&self) -> Option<&Error> {
        (self.bodies.iter())
            .find_map(|body| body.get()?.as_ref().err())
            .or_else(|| match &self.facts {
                Facts::Own { drop_table, .. } => drop_table.get()?.as_ref().err(),
                Facts::Written(written) => written.error(),
            })
    }

    /// How many bodies this process has decoded.
    pub fn decoded(&self) -> usize {
        self.bodies.iter().filter(|b| b.get().is_some()).count()
    }
}

/// The suite functions that one compilation's MIR provides.
#[derive(Clone, Debug)]
pub(crate) struct BuiltinPrefix {
    pub suite: Arc<FileMir>,
    /// Takes the bodies with small functions inlined, if the suite has them.
    pub inlined: bool,
    /// What the compilation reached, or `None` if it provides every function.
    pub reached: Option<FxHashSet<FunctionId>>,
}

impl BuiltinPrefix {
    pub fn provides(&self, id: FunctionId) -> bool {
        self.reached
            .as_ref()
            .is_none_or(|reached| reached.contains(&id))
            && self.suite.has_own_body(id)
    }

    pub fn body(&self, id: FunctionId) -> Result<Option<&Body>, Error> {
        if !self.provides(id) {
            return Ok(None);
        }
        match self.staged() {
            Some(staged) => staged.body(id),
            None => self.suite.own_body(id),
        }
    }

    /// The body as written, whichever form code generation takes.
    pub fn written_body(&self, id: FunctionId) -> Result<Option<&Body>, Error> {
        if !self.provides(id) {
            return Ok(None);
        }
        self.suite.own_body(id)
    }

    /// The suite's functions, if it decodes them on first use.
    pub fn staged(&self) -> Option<&StagedFunctions> {
        let functions = &self.suite.deferred_functions;
        (functions.staged_inlined.as_deref())
            .filter(|_| self.inlined)
            .or(functions.staged.as_deref())
    }
}

fn words(d: &mut Decoder<'_>, count: usize) -> Result<Vec<u32>, Error> {
    let (words, _) = d.read(count * size_of::<u32>())?.as_chunks();
    Ok(words.iter().map(|&word| u32::from_le_bytes(word)).collect())
}

fn offset(value: usize) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_| Error::new("built-in function table is too large"))
}

impl FileMir {
    /// Stores a built-in suite, whose functions [`Self::decode_builtin_suite`]
    /// can read one at a time. `inlined` has the same functions after
    /// [`crate::inline::inline_library`].
    pub fn encode_builtin_suite(
        &self,
        inlined: &FileMir,
        e: &mut Encoder,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> Result<(), Error> {
        self.check_encodable()?;
        self.panic_strategy.encode(e)?;
        items.functions.len().encode(e)?;
        let coroutines = self.encode_staged_functions(e, items, |_| true)?;
        coroutines.encode(e)?;
        e.independent_records(|e| FileDropParameters::collect(items, sigs, self).encode(e))?;
        inlined.encode_staged_functions(e, items, |id| !inlined.bodies.shares(&self.bodies, id))?;
        self.encode_after_functions(e, false, None, None)
    }

    /// Stores the bodies of the functions `stored` and what they name.
    /// Returns those that construct a coroutine.
    fn encode_staged_functions(
        &self,
        e: &mut Encoder,
        items: &ItemTree,
        stored: impl Fn(FunctionId) -> bool,
    ) -> Result<Vec<FunctionId>, Error> {
        let mut index = Vec::with_capacity(items.functions.len());
        e.independent_records(|e| {
            let start = e.bytes_written();
            for (id, _) in items.functions.iter() {
                if let Some(body) = self.bodies.get(id).filter(|_| stored(id)) {
                    e.independent_records(|e| encode_stripped_body(body, e))?;
                }
                index.push(offset(e.bytes_written() - start)?);
            }
            Ok(())
        })?;
        index.iter().try_for_each(|end| end.encode(e))?;

        let mut closures: FxHashMap<FunctionId, Vec<&Body>> = FxHashMap::default();
        for ((id, _), body) in &self.closures {
            if let ClosureOwner::Function(owner) = id.owner {
                closures.entry(owner).or_default().push(body);
            }
        }
        let mut callees = Vec::new();
        let mut coroutines = Vec::new();
        index.clear();
        for (id, _) in items.functions.iter() {
            let mut named = FxHashSet::default();
            let mut constructs_coroutine = false;
            let own = self.bodies.get(id).into_iter();
            let bodies = own.chain(closures.remove(&id).into_iter().flatten());
            for body in bodies.filter(|_| stored(id)) {
                named.extend(body.callees());
                named.extend(body.object_methods(items));
                constructs_coroutine |= crate::auto_traits::constructs_coroutine(items, body);
            }
            if constructs_coroutine {
                coroutines.push(id);
            }
            let start = callees.len();
            callees.extend(named.into_iter().map(FunctionId::into_raw));
            callees[start..].sort_unstable();
            index.push(offset(callees.len())?);
        }
        callees.len().encode(e)?;
        callees.iter().try_for_each(|callee| callee.encode(e))?;
        index.iter().try_for_each(|end| end.encode(e))?;
        Ok(coroutines)
    }

    /// Reads a built-in suite. With `staged`, the bytes were checked when this
    /// compiler staged them, and function bodies are decoded on first use.
    pub fn decode_builtin_suite(
        &mut self,
        d: &mut Decoder<'_>,
        items: &ItemTree,
        sigs: &Signatures,
        staged: bool,
        archive: Option<&Arc<Vec<u8>>>,
    ) -> Result<(), Error> {
        if PanicStrategy::decode(d)? != self.panic_strategy {
            return Err(Error::new("panic strategy mismatch in MIR metadata"));
        }
        let functions = d.length()?;
        if functions != items.functions.len() {
            return Err(Error::new("built-in function count mismatch"));
        }
        let _fields = flux_solve::remember_field_types(sigs);
        let _queries = flux_solve::remember_solver_queries(items, sigs);
        let mut types = FxHashSet::<(Ty, u32)>::default();
        let archive = archive.filter(|_| staged);
        let written = Arc::new(StagedFunctions::decode(d, functions, archive, None)?);
        let inlined = StagedFunctions::decode(d, functions, archive, Some(&written))?;
        if staged {
            self.deferred_functions.staged = Some(written);
            self.deferred_functions.staged_inlined = Some(Arc::new(inlined));
        } else {
            super::boundary::variant_layouts(items, sigs)?;
            let check_types = !d.mir_typing_staged();
            let mut checked = |table: &StagedFunctions, bodies: &mut crate::FunctionBodies| {
                for (id, _) in items.functions.iter() {
                    let Some(record) = table.record(id) else {
                        continue;
                    };
                    let mut record = Decoder::with_ids(record, table.ids.clone());
                    let _length = u32::decode(&mut record)?;
                    let body = decode_function_body(
                        &mut record,
                        items,
                        sigs,
                        id,
                        check_types,
                        &mut types,
                    )?;
                    record.finish()?;
                    bodies.insert(id, body);
                }
                Ok::<_, Error>(())
            };
            checked(&written, &mut self.bodies)?;
            checked(&inlined, &mut crate::FunctionBodies::default())?;
        }
        let values = self.decode_after_functions(d, items, sigs, 1, None, &mut types)?;
        self.validate_values(&values, items, sigs)
    }
}
