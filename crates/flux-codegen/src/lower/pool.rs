//! Instances that the executables of one build lower once.
//!
//! An instance that names nothing of an executable's crate means the same in
//! every program with the same other crates ([`shared`]), and programs with
//! equal dependencies give equal ids to everything outside their own crate.
//! While [`share_instances`] is in force, an optimized whole program that gets
//! to lowering therefore claims the shared instances that no other program
//! lowers yet. It lowers those, publishes them, and copies the others from the
//! programs that claimed them. Nobody waits before its own claims are
//! published, so programs cannot wait for each other in a circle.
//!
//! Besides those crates, lowering an instance reads whether it and its callees
//! are reified, because that picks a calling convention, and the signature that
//! the program declares for a C function. Both can differ between programs. An
//! instance that refers to a name for which they do is not copied. So a
//! program's module does not depend on which other programs compile with it.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use flux_hir::CrateId;

use super::*;
use crate::partition::{hash_data_digest, hash_function, parallel};

/// How a program shares instances with the others of its build.
#[derive(Clone, Copy)]
pub struct SharedLowering {
    /// Identifies everything that the programs must have in common: the
    /// configuration, and the contents, order and names of the crates that
    /// they depend on.
    pub environment: [u8; 32],
    /// Lower every instance, and check those that other programs lowered.
    pub verify: bool,
}

/// The programs with one environment, and who lowers what.
#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// That of the first program. One with another cannot join.
    prefix: Option<Prefix>,
    /// The program that lowers each instance, by its number.
    claims: FxHashMap<Instance, u32>,
    programs: Vec<Program>,
}

#[derive(Default)]
struct Program {
    /// Whether another program waits for its instances, or will.
    wanted: bool,
    pool: Published,
}

#[derive(Default)]
enum Published {
    #[default]
    Pending,
    Ready(Arc<Pool>),
    /// It has nothing for the others, who lower its instances themselves.
    Withdrawn,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn withdraw(&mut self, number: u32) {
        self.claims.retain(|_, by| *by != number);
        self.programs[number as usize].pool = Published::Withdrawn;
    }
}

#[derive(Default)]
struct Open {
    scopes: usize,
    /// How many programs compile and have not joined a slot yet.
    expected: usize,
    slots: FxHashMap<[u8; 32], Arc<Slot>>,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

fn open() -> MutexGuard<'static, Option<Open>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lets the whole programs that this process lowers until the guard drops
/// share instances.
pub fn share_instances() -> impl Drop {
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            let mut open = open();
            if let Some(state) = open.as_mut() {
                state.scopes -= 1;
                if state.scopes == 0 {
                    *open = None;
                }
            }
        }
    }
    open().get_or_insert_default().scopes += 1;
    Close
}

/// Announces an executable that will be lowered, so that the others keep
/// instances for it. Has no effect outside [`share_instances`].
pub fn expect_program() {
    if let Some(open) = open().as_mut() {
        open.expected += 1;
    }
}

/// A program that shares instances with others.
pub(super) struct Member {
    slot: Arc<Slot>,
    number: u32,
}

/// Claims the shared instances among `owned` that no other program lowers.
/// Also returns the number of the program that lowers each instance, or `None`
/// for those that this one has to lower.
pub(super) fn join(
    environment: [u8; 32],
    items: &flux_hir::ItemTree,
    own: CrateId,
    owned: &[Instance],
) -> Option<(Member, Vec<Option<u32>>)> {
    let slot = {
        let mut open = open();
        let open = open.as_mut()?;
        let slot = Arc::clone(open.slots.entry(environment).or_default());
        // After the last program, the pools live as long as their users.
        open.expected = open.expected.saturating_sub(1);
        if open.expected == 0 {
            open.slots.clear();
        }
        slot
    };
    let prefix = Prefix::new(items, own)?;
    let shared = shared::SharedInstances::new(items, &[own]);
    let shared: Vec<bool> = owned.iter().map(|&it| shared.is_shared(it)).collect();
    let mut state = slot.lock();
    let State {
        prefix: first,
        claims,
        programs,
    } = &mut *state;
    if *first.get_or_insert(prefix) != prefix {
        return None;
    }
    let number = programs.len() as u32;
    programs.push(Program::default());
    let sources = (owned.iter().zip(shared))
        .map(|(&instance, shared)| {
            let by = shared.then(|| *claims.entry(instance).or_insert(number))?;
            (by != number).then(|| {
                programs[by as usize].wanted = true;
                by
            })
        })
        .collect();
    drop(state);
    Some((Member { slot, number }, sources))
}

impl Member {
    /// Gives its instances to the other programs, if there are any.
    pub(super) fn publish(&self, pool: impl FnOnce() -> Pool) {
        let expected = open().as_ref().is_some_and(|open| open.expected > 0);
        {
            let mut state = self.slot.lock();
            if !state.programs[self.number as usize].wanted && !expected {
                state.withdraw(self.number);
                return;
            }
        }
        let pool = Arc::new(pool());
        self.slot.lock().programs[self.number as usize].pool = Published::Ready(pool);
        self.slot.changed.notify_all();
    }

    /// Waits for what program `number` publishes.
    fn pool(&self, number: u32) -> Option<Arc<Pool>> {
        let state = self.slot.lock();
        let pending = |state: &State| {
            let program = &state.programs[number as usize];
            matches!(program.pool, Published::Pending)
        };
        let state = if pending(&state) {
            // Its lowering can use the job slots of this program.
            crate::workers::lend(crate::workers::limit().get(), || {
                (self.slot.changed)
                    .wait_while(state, |state| pending(state))
                    .unwrap_or_else(PoisonError::into_inner)
            })
        } else {
            state
        };
        match &state.programs[number as usize].pool {
            Published::Ready(pool) => Some(Arc::clone(pool)),
            _ => None,
        }
    }

    /// Finds the instances that the program of `ctx` can copy. `sources` says
    /// which program lowers each of `owned`.
    pub(super) fn copies(
        &self,
        ctx: &Ctx<'_>,
        own: CrateId,
        owned: &[Instance],
        sources: &[Option<u32>],
    ) -> Copies {
        let mut numbers: Vec<u32> = sources.iter().copied().flatten().collect();
        numbers.sort_unstable();
        numbers.dedup();
        let pools: Vec<_> = (numbers.iter())
            .filter_map(|&number| {
                let pool = self.pool(number)?;
                let differs = pool.differs(ctx, own);
                Some((number, pool, differs))
            })
            .collect();
        let found = (owned.iter().zip(sources))
            .map(|(instance, source)| {
                let pool = pools.iter().position(|&(it, ..)| Some(it) == *source)?;
                let (_, from, differs) = &pools[pool];
                let &(first, count) = from.instances.get(instance)?;
                let functions = first as usize..first as usize + usize::from(count);
                let equal = differs[functions].iter().all(|differs| !differs);
                equal.then_some(Found { pool, first, count })
            })
            .collect();
        Copies {
            pools: pools.into_iter().map(|(_, pool, _)| pool).collect(),
            found,
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        let mut state = self.slot.lock();
        if matches!(
            state.programs[self.number as usize].pool,
            Published::Pending
        ) {
            state.withdraw(self.number);
            drop(state);
            self.slot.changed.notify_all();
        }
    }
}

/// Where a program finds an instance that another one lowered.
#[derive(Clone, Copy)]
struct Found {
    pool: usize,
    /// The first of its functions there, and their number.
    first: u32,
    count: u8,
}

/// The instances that a program copies.
pub(super) struct Copies {
    pools: Vec<Arc<Pool>>,
    /// For each instance of the program, if it is copied.
    found: Vec<Option<Found>>,
}

/// The shared instances of a program, as it lowered them.
pub(super) struct Pool {
    /// For each instance, the first of its functions and their number.
    instances: FxHashMap<Instance, (u32, u8)>,
    /// How many of `functions` are theirs.
    instance_functions: usize,
    reified: FxHashSet<Instance>,
    external_signatures: FxHashMap<String, Signature>,
    /// The functions of the instances, and then the generated ones.
    functions: Vec<Function>,
    data: Vec<DataObject>,
    /// For each function and then each data object, the generated functions
    /// and the data it refers to, numbered in the same way.
    uses: Vec<Vec<u32>>,
    call_hints: crate::CallHints,
    push_layouts: FxHashMap<String, push_slots::VecLayout>,
}

/// How many functions, types, traits and constants come before those of the
/// program's own crate. Equal ids mean equal items in two programs only below.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Prefix([usize; 4]);

impl Prefix {
    /// `None` if the own crate's items are not the last ones.
    fn new(items: &flux_hir::ItemTree, own: CrateId) -> Option<Self> {
        let krate = |module: flux_hir::ModuleId| items.modules[module].krate == own;
        fn split(mut own: impl Iterator<Item = bool>) -> Option<usize> {
            let first = own.by_ref().take_while(|is_own| !is_own).count();
            own.all(|is_own| is_own).then_some(first)
        }
        Some(Prefix([
            split(
                items
                    .functions
                    .iter()
                    .map(|(_, item)| krate(item.loc.module)),
            )?,
            split(items.structs.iter().map(|(_, item)| krate(item.loc.module)))?,
            split(items.traits.iter().map(|(_, item)| krate(item.loc.module)))?,
            split(items.consts.iter().map(|(_, item)| krate(item.loc.module)))?,
        ]))
    }
}

/// The names of the functions and data that `function` refers to.
fn names(function: &Function) -> impl Iterator<Item = &str> {
    (function.callees().map(|(_, callee)| callee.name.as_str()))
        .chain(function.data_symbols().map(|(_, name)| name))
        .chain(function.personality.as_deref())
}

/// The names that `data` refers to.
fn pointers(data: &DataObject) -> impl Iterator<Item = &str> {
    (data.init.iter().flat_map(|init| &init.items)).filter_map(|item| match item {
        DataItem::Ptr { symbol, .. } => Some(symbol.as_str()),
        _ => None,
    })
}

impl Pool {
    /// What other programs can take from one that lowered `lowered` to
    /// `functions`.
    pub(super) fn new(
        ctx: &Ctx<'_>,
        own: CrateId,
        lowered: &[Instance],
        functions: &[Function],
    ) -> Self {
        let items = &ctx.hir.items;
        let shared = shared::SharedInstances::new(items, &[own]);
        let mut instances = FxHashMap::default();
        let mut taken: Vec<&Function> = Vec::new();
        let mut first = 0;
        for &instance in lowered {
            let count = 1 + usize::from(ctx.has_pointer_wrapper(instance));
            if shared.is_shared(instance) {
                instances.insert(instance, (taken.len() as u32, count as u8));
                taken.extend(&functions[first..first + count]);
            }
            first += count;
        }
        let instance_functions = taken.len();
        // Workers may have made one definition each, and then they are equal.
        let mut made: FxHashMap<&str, u32> = FxHashMap::default();
        for function in &ctx.generated_functions {
            made.entry(&function.name).or_insert_with(|| {
                taken.push(function);
                taken.len() as u32 - 1
            });
        }
        let mut data: Vec<&DataObject> = Vec::new();
        for defined in [true, false] {
            for object in ctx.data.iter().filter(|it| it.init.is_some() == defined) {
                made.entry(&object.name).or_insert_with(|| {
                    data.push(object);
                    (taken.len() + data.len()) as u32 - 1
                });
            }
        }
        let uses = parallel(taken.len() + data.len(), |definition| {
            let find = |name: &str| made.get(name).copied();
            let mut uses: Vec<u32> = match definition.checked_sub(taken.len()) {
                None => names(taken[definition]).filter_map(find).collect(),
                Some(object) => pointers(data[object]).filter_map(find).collect(),
            };
            uses.sort_unstable();
            uses.dedup();
            uses
        });
        Pool {
            instances,
            instance_functions,
            reified: (ctx.collected.reified.iter().copied())
                .filter(|&instance| shared.is_shared(instance))
                .collect(),
            external_signatures: ctx.external_signatures.clone(),
            functions: parallel(taken.len(), |function| taken[function].clone()),
            data: data.into_iter().cloned().collect(),
            uses,
            call_hints: ctx.call_hints.clone(),
            push_layouts: ctx.push_layouts.clone(),
        }
    }

    /// Which definitions the program of `ctx` would lower differently, because
    /// they refer to a name that means something else there.
    fn differs(&self, ctx: &Ctx<'_>, own: CrateId) -> Vec<bool> {
        let items = &ctx.hir.items;
        let shared = shared::SharedInstances::new(items, &[own]);
        let reified = &ctx.collected.reified;
        let mut other = FxHashSet::default();
        for &instance in (reified.iter())
            .filter(|&it| !self.reified.contains(it) && shared.is_shared(*it))
            .chain(self.reified.iter().filter(|&it| !reified.contains(it)))
        {
            let symbol = instance_symbol(ctx.hir, ctx.symbols, instance);
            other.insert(format!("{symbol}.__flux_reify"));
            other.insert(symbol);
        }
        for (name, signature) in &self.external_signatures {
            if ctx.external_signatures.get(name) != Some(signature) {
                other.insert(name.clone());
            }
        }
        // What refers to one of them, and the instances that refer to that.
        let mut differs = if other.is_empty() {
            vec![false; self.uses.len()]
        } else {
            parallel(self.uses.len(), |definition| {
                let differs = |name: &str| other.contains(name);
                match definition.checked_sub(self.functions.len()) {
                    None => {
                        let function = &self.functions[definition];
                        differs(&function.name) || names(function).any(differs)
                    }
                    Some(data) => pointers(&self.data[data]).any(differs),
                }
            })
        };
        let mut changed = !other.is_empty();
        while std::mem::take(&mut changed) {
            for (definition, uses) in self.uses.iter().enumerate() {
                if !differs[definition] && uses.iter().any(|&used| differs[used as usize]) {
                    differs[definition] = true;
                    changed = true;
                }
            }
        }
        differs
    }

    /// Marks in `reached` the generated functions and the data that the
    /// functions of `copied` instances refer to, and those functions.
    fn reach(&self, copied: impl Iterator<Item = Found>) -> Vec<bool> {
        let mut reached = vec![false; self.uses.len()];
        let mut pending: Vec<u32> = copied
            .flat_map(|copy| copy.first..copy.first + u32::from(copy.count))
            .collect();
        while let Some(definition) = pending.pop() {
            if !std::mem::replace(&mut reached[definition as usize], true) {
                pending.extend(&self.uses[definition as usize]);
            }
        }
        reached
    }
}

impl Copies {
    /// Nothing for a program with `instances` of them.
    pub(super) fn none(instances: usize) -> Self {
        Copies {
            pools: Vec::new(),
            found: vec![None; instances],
        }
    }

    /// Whether the program copies its instance at `index`.
    pub(super) fn has(&self, index: usize) -> bool {
        self.found[index].is_some()
    }

    pub(super) fn count(&self) -> usize {
        self.found.iter().flatten().count()
    }

    /// The instances that come from each pool.
    fn by_pool(&self) -> impl Iterator<Item = (&Pool, impl Iterator<Item = Found>)> {
        self.pools.iter().enumerate().map(|(index, pool)| {
            let copied = self.found.iter().flatten().copied();
            (&**pool, copied.filter(move |copy| copy.pool == index))
        })
    }

    /// The functions of all of `owned` in order: copies, and those that the
    /// program lowered itself, which `own` takes from for each instance. Also
    /// adds what the copies refer to.
    pub(super) fn take(
        &self,
        ctx: &mut Ctx<'_>,
        owned: &[Instance],
        mut own: impl FnMut(usize) -> Option<Function>,
    ) -> Vec<Function> {
        for (pool, copied) in self.by_pool() {
            let reached = pool.reach(copied);
            for definition in (pool.instance_functions..reached.len()).filter(|&it| reached[it]) {
                match definition.checked_sub(pool.functions.len()) {
                    None => {
                        let function = pool.functions[definition].clone();
                        ctx.generated_functions.push(function);
                    }
                    Some(data) => ctx.data.push(pool.data[data].clone()),
                }
            }
            // Both tables are read by the names of functions in the module.
            (ctx.call_hints.last)
                .extend((pool.call_hints.last.iter()).map(|(name, &it)| (name.clone(), it)));
            (ctx.call_hints.unwrap).extend(pool.call_hints.unwrap.iter().cloned());
            (ctx.push_layouts)
                .extend((pool.push_layouts.iter()).map(|(name, &it)| (name.clone(), it)));
        }
        let copies = parallel(owned.len(), |index| {
            let copy = self.found[index]?;
            let functions = copy.first as usize..copy.first as usize + usize::from(copy.count);
            Some(self.pools[copy.pool].functions[functions].to_vec())
        });
        ctx.uses_abort |= (copies.iter().flatten().flatten())
            .any(|function| names(function).any(|name| name == "abort"));
        let mut functions = Vec::with_capacity(owned.len());
        for (index, copied) in copies.into_iter().enumerate() {
            match copied {
                Some(copied) => functions.extend(copied),
                None => {
                    let count = 1 + usize::from(ctx.has_pointer_wrapper(owned[index]));
                    functions.extend((0..count).map_while(|_| own(index)));
                }
            }
        }
        functions
    }

    /// Compares the copies with `functions`, which the program lowered itself
    /// for all of `owned`. Returns the names of those that differ.
    pub(super) fn differences(
        &self,
        ctx: &Ctx<'_>,
        owned: &[Instance],
        functions: &[Function],
    ) -> Vec<String> {
        let mut own: FxHashMap<&str, &Function> = (ctx.generated_functions.iter())
            .map(|function| (function.name.as_str(), function))
            .collect();
        let mut rest = functions.iter();
        let mut differences = Vec::new();
        for (&instance, copy) in owned.iter().zip(&self.found) {
            let count = 1 + usize::from(ctx.has_pointer_wrapper(instance));
            let functions = rest.by_ref().take(count);
            if copy.is_some_and(|copy| usize::from(copy.count) != count) {
                differences.extend(functions.map(|function| function.name.clone()));
            } else {
                own.extend(functions.map(|function| (function.name.as_str(), function)));
            }
        }
        let mut data: FxHashMap<&str, &DataObject> = FxHashMap::default();
        for object in &ctx.data {
            let known = data.entry(&object.name).or_insert(object);
            if known.init.is_none() {
                *known = object;
            }
        }
        for (pool, copied) in self.by_pool() {
            let reached = pool.reach(copied);
            for definition in (0..reached.len()).filter(|&it| reached[it]) {
                let (name, equal) = match definition.checked_sub(pool.functions.len()) {
                    None => {
                        let copy = &pool.functions[definition];
                        let hash = hash_function(copy, &pool.call_hints);
                        let equal = (own.get(copy.name.as_str()))
                            .is_some_and(|own| hash_function(own, &ctx.call_hints) == hash);
                        (&copy.name, equal)
                    }
                    Some(object) => {
                        let copy = &pool.data[object];
                        let equal = (data.get(copy.name.as_str()))
                            .is_some_and(|own| hash_data_digest(own) == hash_data_digest(copy));
                        (&copy.name, equal)
                    }
                };
                if !equal {
                    differences.push(name.clone());
                }
            }
        }
        differences
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "
        struct Own(u32);
        impl Drop for Own { fn drop(&mut self) { println!(\"{}\", self.0); } }
        fn main() {
            let length: fn(&Vec<u32>) -> usize = Vec::len;
            let text: fn(&str) -> String = str::to_owned;
            let mut words = vec![text(\"b\"), text(\"a\")];
            words.sort();
            let own: Vec<Own> = (0..3).map(Own).collect();
            println!(\"{} {words:?} {}\", length(&vec![1, 2]), own.len());
        }";
    // It calls what the first one takes the address of, and the reverse.
    const SECOND: &str = "
        struct Own(String);
        fn main() {
            let sort: fn(&mut [String]) = <[String]>::sort;
            let mut words = vec![\"b\".to_owned(), \"a\".to_owned()];
            sort(&mut words);
            let mut numbers: Vec<u32> = vec![3, 1];
            numbers.extend_from_slice(&[2]);
            numbers.push(4);
            let own: Vec<Own> = words.iter().cloned().map(Own).collect();
            println!(\"{} {words:?} {} {:?}\", numbers.len(), own[0].0, numbers.iter().max());
        }";

    fn lower(text: &str, shared: Option<SharedLowering>) -> LoweredCrate {
        let (_, _, hir) = flux_hir::lower_text("main.rs", text);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let identities = [(hir.items.main_crate(), [1; 32])];
        let full = crate::ObjectOptimization::Tier(crate::OptimizationTier::Full);
        match shared {
            Some(it) => lower_shared_program(&hir, &typed, &mir, &identities, full, None, it),
            None => lower_program(&hir, &typed, &mir, &identities, full, None, None),
        }
        .unwrap()
    }

    /// The module of a program, with each definition as its name and hash.
    fn contents(program: &LoweredCrate) -> Vec<(String, [u8; 32])> {
        let module = &program.module;
        (module.functions.iter())
            .map(|it| (it.name.clone(), hash_function(it, &program.call_hints)))
            .chain((module.data.iter()).map(|it| (it.name.clone(), hash_data_digest(it))))
            .chain((module.decls.iter()).map(|it| (it.name.clone(), [0; 32])))
            .collect()
    }

    fn shared(tag: u8, verify: bool) -> Option<SharedLowering> {
        Some(SharedLowering {
            environment: [tag; 32],
            verify,
        })
    }

    /// The programs of a process share what they announce.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn a_program_with_copies_equals_the_one_lowered_alone() {
        let _test = ONE_AT_A_TIME.lock();
        let alone = [FIRST, SECOND].map(|text| contents(&lower(text, None)));
        let _scope = share_instances();
        for (tag, order) in [(1, [0, 1]), (2, [1, 0])] {
            // The first, two copies of the second, and one that never comes.
            (0..4).for_each(|_| expect_program());
            let [first, second] = order;
            let texts = [FIRST, SECOND];
            assert!(contents(&lower(texts[first], shared(tag, false))) == alone[first]);
            assert!(contents(&lower(texts[second], shared(tag, false))) == alone[second]);
            let slot = Arc::clone(&open().as_ref().unwrap().slots[&[tag; 32]]);
            let state = slot.lock();
            let [first, second] = [0, 1].map(|number| match &state.programs[number].pool {
                Published::Ready(pool) => pool.instances.len(),
                _ => panic!("program {number} publishes"),
            });
            // What the second program shares is mostly in the first one's pool.
            assert!(first > 50 && second < first, "{first} {second}");
            drop(state);
            // It panics if a copy differs from what the program lowers.
            lower(texts[order[1]], shared(tag, true));
            open().as_mut().unwrap().expected = 0;
        }
    }

    #[test]
    fn a_program_keeps_no_instances_that_nobody_will_copy() {
        let _test = ONE_AT_A_TIME.lock();
        let alone = contents(&lower(SECOND, None));
        assert!(contents(&lower(SECOND, shared(3, false))) == alone);
        let _scope = share_instances();
        expect_program();
        expect_program();
        let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() {}");
        let (items, main) = (&hir.items, hir.items.main_crate());
        let instance = Instance {
            function: FunctionId::from_raw(0),
            args: Ty::list(&[]),
        };
        let (member, sources) = join([3; 32], items, main, &[instance]).unwrap();
        assert!(sources == [None]);
        let (other, sources) = join([3; 32], items, main, &[instance]).unwrap();
        assert!(sources == [Some(0)]);
        // A program that gives up keeps nobody waiting.
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| other.pool(0).is_none());
            drop(member);
            assert!(waiting.join().unwrap());
        });
        // The last program has no one to publish for, and frees its claims.
        other.publish(|| unreachable!("nobody wants the instances"));
        let slot = Arc::clone(&other.slot);
        assert!(slot.lock().claims.is_empty());
        assert!(open().as_ref().unwrap().slots.is_empty());
    }
}
