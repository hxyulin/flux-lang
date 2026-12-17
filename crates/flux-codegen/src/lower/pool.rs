//! Instances that the executables of one build lower once.
//!
//! An instance that names nothing of an executable's crate means the same in
//! every program with the same other crates ([`shared`]), and programs with
//! equal dependencies give equal ids to everything outside their own crate.
//! While [`share_instances`] is in force, the first optimized whole program
//! that gets to lowering therefore lowers its instances and publishes the
//! shared ones, and the others wait for it and copy what they need.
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

/// A pool and how its programs get to it.
#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Whether a program lowers the instances for the others.
    led: bool,
    waiting: usize,
    pool: Option<Arc<Pool>>,
    /// The program that led had nothing to publish. The others do not try in
    /// turn, because each would wait for the one before.
    closed: bool,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct Open {
    scopes: usize,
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

/// What a program does about the instances that others may need too.
pub(super) enum Role {
    /// No other program shares them.
    Alone,
    /// It lowers them and has to [`Lead::publish`] them.
    Lead(Lead),
    /// Another program did.
    Follow(Arc<Pool>),
}

/// The duty to publish a pool.
pub(super) struct Lead(Arc<Slot>);

impl Drop for Lead {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        if state.pool.is_none() {
            state.closed |= state.waiting > 0;
            state.led = false;
        }
        drop(state);
        self.0.changed.notify_all();
    }
}

/// Finds out what the program does, and waits if another one lowers.
pub(super) fn join(environment: [u8; 32]) -> Role {
    let slot = match open().as_mut() {
        Some(open) => Arc::clone(open.slots.entry(environment).or_default()),
        None => return Role::Alone,
    };
    let mut state = slot.lock();
    if state.led {
        state.waiting += 1;
        state = crate::workers::lend(crate::workers::limit().get(), || {
            (slot.changed)
                .wait_while(state, |state| state.led && state.pool.is_none())
                .unwrap_or_else(PoisonError::into_inner)
        });
        state.waiting -= 1;
    }
    if let Some(pool) = &state.pool {
        return Role::Follow(Arc::clone(pool));
    }
    if state.closed {
        return Role::Alone;
    }
    state.led = true;
    drop(state);
    Role::Lead(Lead(slot))
}

impl Lead {
    /// Gives the pool to the other programs, if any waits for it. Without one,
    /// a program that gets here later lowers its instances itself.
    pub(super) fn publish(self, pool: impl FnOnce() -> Option<Pool>) {
        if self.0.lock().waiting > 0 {
            let pool = pool().map(Arc::new);
            self.0.lock().pool = pool;
        }
    }
}

/// The shared instances of a program, as it lowered them.
pub(super) struct Pool {
    /// The first id of each kind that belongs to the program's own crate.
    prefix: Prefix,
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
#[derive(PartialEq, Eq)]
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
    /// What other programs can take from one that lowered `owned` to
    /// `functions`. `None` if its ids mean nothing to them.
    pub(super) fn new(
        ctx: &Ctx<'_>,
        own: CrateId,
        owned: &[Instance],
        functions: &[Function],
    ) -> Option<Self> {
        let items = &ctx.hir.items;
        let prefix = Prefix::new(items, own)?;
        let shared = shared::SharedInstances::new(items, &[own]);
        let mut instances = FxHashMap::default();
        let mut taken: Vec<&Function> = Vec::new();
        let mut first = 0;
        for &instance in owned {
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
        Some(Pool {
            prefix,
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
        })
    }

    /// Which of `owned` the program of `ctx` can take.
    pub(super) fn select(&self, ctx: &Ctx<'_>, own: CrateId, owned: &[Instance]) -> Vec<bool> {
        let items = &ctx.hir.items;
        if Prefix::new(items, own).as_ref() != Some(&self.prefix) {
            return vec![false; owned.len()];
        }
        // The names that mean something else in the other program.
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
        (owned.iter())
            .map(|instance| {
                self.instances.get(instance).is_some_and(|&(first, count)| {
                    let functions = first as usize..first as usize + count as usize;
                    differs[functions].iter().all(|differs| !differs)
                })
            })
            .collect()
    }

    /// Copies the instances among `owned` that `taken` marks, and what they
    /// refer to. `lowered` holds the functions of the others. Returns those of
    /// all of them in order.
    pub(super) fn take(
        &self,
        ctx: &mut Ctx<'_>,
        owned: &[Instance],
        taken: &[bool],
        lowered: Vec<Function>,
    ) -> Vec<Function> {
        let mut reached = vec![false; self.uses.len()];
        let mut pending = Vec::new();
        // The functions of each instance, in the pool or in `lowered`.
        let mut sources = Vec::with_capacity(owned.len());
        for (&instance, &taken) in owned.iter().zip(taken) {
            if taken {
                let (first, count) = self.instances[&instance];
                sources.extend((first..first + u32::from(count)).map(Some));
                pending.extend(first..first + u32::from(count));
            } else {
                let count = 1 + usize::from(ctx.has_pointer_wrapper(instance));
                sources.extend(std::iter::repeat_n(None, count));
            }
        }
        while let Some(definition) = pending.pop() {
            if !std::mem::replace(&mut reached[definition as usize], true) {
                pending.extend(&self.uses[definition as usize]);
            }
        }
        for definition in (self.instance_functions..reached.len()).filter(|&it| reached[it]) {
            match definition.checked_sub(self.functions.len()) {
                None => {
                    let function = self.functions[definition].clone();
                    ctx.generated_functions.push(function);
                }
                Some(data) => ctx.data.push(self.data[data].clone()),
            }
        }
        // Both tables are read by the names of functions in the module.
        (ctx.call_hints.last)
            .extend((self.call_hints.last.iter()).map(|(name, &it)| (name.clone(), it)));
        (ctx.call_hints.unwrap).extend(self.call_hints.unwrap.iter().cloned());
        (ctx.push_layouts).extend((self.push_layouts.iter()).map(|(name, &it)| (name.clone(), it)));
        let mut copies = parallel(sources.len(), |function| {
            sources[function].map(|source| self.functions[source as usize].clone())
        });
        ctx.uses_abort |=
            (copies.iter().flatten()).any(|function| names(function).any(|name| name == "abort"));
        let mut lowered = lowered.into_iter();
        for function in copies.iter_mut().filter(|function| function.is_none()) {
            *function = lowered.next();
        }
        debug_assert!(lowered.next().is_none());
        copies.into_iter().flatten().collect()
    }

    /// Compares the instances that `taken` marks with the same program's own
    /// `functions` for all of `owned`. Returns the names of those that differ.
    pub(super) fn differences(
        &self,
        ctx: &Ctx<'_>,
        owned: &[Instance],
        taken: &[bool],
        functions: &[Function],
    ) -> Vec<String> {
        let hints = |hints: &crate::CallHints, function| hash_function(function, hints);
        let generated: FxHashMap<&str, &Function> = (ctx.generated_functions.iter())
            .map(|function| (function.name.as_str(), function))
            .collect();
        let mut data: FxHashMap<&str, &DataObject> = FxHashMap::default();
        for object in &ctx.data {
            let known = data.entry(&object.name).or_insert(object);
            if known.init.is_none() {
                *known = object;
            }
        }
        let mut differences = Vec::new();
        let mut reached = vec![false; self.uses.len()];
        let mut pending = Vec::new();
        let mut functions = functions.iter();
        for (&instance, &taken) in owned.iter().zip(taken) {
            let count = 1 + usize::from(ctx.has_pointer_wrapper(instance));
            let own: Vec<_> = functions.by_ref().take(count).collect();
            if !taken {
                continue;
            }
            let (first, copies) = self.instances[&instance];
            let first = first as usize;
            let pooled = &self.functions[first..first + usize::from(copies)];
            pending.extend(first as u32..(first + pooled.len()) as u32);
            let equal = own.len() == pooled.len()
                && own.iter().zip(pooled).all(|(own, pooled)| {
                    hints(&ctx.call_hints, own) == hints(&self.call_hints, pooled)
                });
            if !equal {
                differences.push(pooled[0].name.clone());
            }
        }
        while let Some(definition) = pending.pop() {
            let definition = definition as usize;
            if std::mem::replace(&mut reached[definition], true) {
                continue;
            }
            pending.extend(&self.uses[definition]);
            match definition.checked_sub(self.functions.len()) {
                None if definition < self.instance_functions => {}
                None => {
                    let pooled = &self.functions[definition];
                    let equal = generated.get(pooled.name.as_str()).is_some_and(|own| {
                        hints(&ctx.call_hints, own) == hints(&self.call_hints, pooled)
                    });
                    if !equal {
                        differences.push(pooled.name.clone());
                    }
                }
                Some(object) => {
                    let pooled = &self.data[object];
                    let equal = (data.get(pooled.name.as_str()))
                        .is_some_and(|own| hash_data_digest(own) == hash_data_digest(pooled));
                    if !equal {
                        differences.push(pooled.name.clone());
                    }
                }
            }
        }
        differences
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEADER: &str = "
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
    // It calls what the leader takes the address of, and the reverse.
    const FOLLOWER: &str = "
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

    fn slot(environment: [u8; 32]) -> Arc<Slot> {
        let mut open = open();
        let slots = &mut open.as_mut().expect("instances are shared").slots;
        Arc::clone(slots.entry(environment).or_default())
    }

    #[test]
    fn a_copied_program_equals_the_one_lowered_alone() {
        let alone = [LEADER, FOLLOWER].map(|text| contents(&lower(text, None)));
        let _scope = share_instances();
        let shared = |tag, verify| SharedLowering {
            environment: [tag; 32],
            verify,
        };
        // As if another program waited for the first one.
        slot([1; 32]).lock().waiting = 1;
        assert!(contents(&lower(LEADER, Some(shared(1, false)))) == alone[0]);
        let pool = (slot([1; 32]).lock().pool.clone()).expect("the leader publishes");
        assert!(pool.instances.len() > 50, "{}", pool.instances.len());
        assert!(contents(&lower(FOLLOWER, Some(shared(1, false)))) == alone[1]);
        // It panics if the two lowered anything differently.
        lower(FOLLOWER, Some(shared(1, true)));
        // Another environment has a pool of its own, and the next program
        // lowers for itself if nobody waited for the one before.
        assert!(contents(&lower(FOLLOWER, Some(shared(2, false)))) == alone[1]);
        assert!(slot([2; 32]).lock().pool.is_none());
        assert!(contents(&lower(LEADER, Some(shared(2, false)))) == alone[0]);
    }

    #[test]
    fn programs_do_not_wait_for_one_that_gives_up() {
        let _scope = share_instances();
        let environment = [3; 32];
        let Role::Lead(lead) = join(environment) else {
            panic!("the first program leads");
        };
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| matches!(join(environment), Role::Alone));
            while slot(environment).lock().waiting == 0 {
                std::thread::yield_now();
            }
            drop(lead);
            assert!(waiting.join().unwrap());
        });
        assert!(matches!(join(environment), Role::Alone));
        // Without anybody waiting, the next program may lead.
        let Role::Lead(lead) = join([4; 32]) else {
            panic!("the first program leads");
        };
        drop(lead);
        assert!(matches!(join([4; 32]), Role::Lead(_)));
    }
}
