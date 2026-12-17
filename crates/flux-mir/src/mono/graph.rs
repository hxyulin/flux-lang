//! What every instance of a program uses, kept for the program's next build.
//!
//! Scanning an instance reads the MIR bodies that identify it and the
//! program's items, signatures and constants. While those are the same, an
//! instance with unchanged bodies uses what it used in the last build. The
//! collection then takes the answer from a [`Graph`] and scans only the other
//! instances.
//!
//! The graph names instances by their number, its *node*. A later graph of
//! the same program keeps the nodes of the earlier one and adds its own, so
//! that storing it encodes only the new types.

use std::sync::Arc;

use flux_hir::flib::{
    CrateItems, Decode, Decoder, Encode, Encoder, IdKind, IdMap, REMOVED, Renumbering,
};
use rustc_hash::FxHashMap;

use super::Instance;

/// No node, instance or identity.
pub const ABSENT: u32 = u32::MAX;

/// The bit of a use that takes the address of its node. Other uses need the
/// node's code.
pub(super) const REIFIED: u32 = 1 << 31;

/// How many nodes share one table of encoded types. Each group decodes on
/// its own, so a graph is read on several threads.
const GROUP: usize = 2048;

/// The instances of a program and what each of them uses.
#[derive(Default, Clone)]
pub struct Graph {
    pub(super) nodes: Vec<Instance>,
    pub(super) index: FxHashMap<Instance, u32>,
    /// The identity of the body that each node's uses were found in, by its
    /// number in `identities`, or [`ABSENT`] for a node without known uses.
    bodies: Vec<u32>,
    identities: Vec<[u8; 32]>,
    use_ends: Vec<u32>,
    uses: Vec<u32>,
    /// The encoded nodes: each group's end in `nodes` and its bytes.
    groups: Vec<(u32, Arc<[u8]>)>,
}

/// What a collection takes from the last build of the program.
#[derive(Clone, Copy)]
pub struct Replay<'a> {
    /// The last build's graph. Without one, every instance is scanned.
    pub graph: Option<&'a Arc<Graph>>,
    /// The identity of the bodies that an instance is made from, or `None`
    /// when it is unknown and the instance must be scanned again.
    pub body: &'a (dyn Fn(Instance) -> Option<[u8; 32]> + Sync),
}

/// What a collection with a [`Replay`] found, besides its instances.
#[derive(Debug, Default)]
pub struct Replayed {
    /// The node of each instance.
    pub nodes: Vec<u32>,
    /// Whether each instance's uses come from the last build.
    pub known: Vec<bool>,
    base: Option<Arc<Graph>>,
    /// The nodes after the base graph's.
    added: Vec<Instance>,
    /// The nodes scanned in this build: the body they were found in and
    /// where their uses end in `uses`.
    scanned: Vec<(u32, Option<[u8; 32]>, u32)>,
    uses: Vec<u32>,
    /// The nodes whose address is taken, ascending.
    pub reified: Vec<u32>,
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Graph")
            .field("nodes", &self.nodes.len())
            .finish_non_exhaustive()
    }
}

impl Graph {
    pub fn nodes(&self) -> usize {
        self.nodes.len()
    }

    /// What `node` uses, if it was found in the body that `identity` names.
    pub(super) fn uses(&self, node: u32, identity: Option<[u8; 32]>) -> Option<&[u32]> {
        let node = node as usize;
        let body = *self.identities.get(*self.bodies.get(node)? as usize)?;
        (identity == Some(body)).then(|| {
            let start = match node {
                0 => 0,
                _ => self.use_ends[node - 1] as usize,
            };
            &self.uses[start..self.use_ends[node] as usize]
        })
    }

    /// For each node, whether it is one of `nodes`, uses one of them, or has
    /// no known uses.
    pub fn affected_by(&self, nodes: &[u32]) -> Vec<bool> {
        let mut affected: Vec<bool> = self.bodies.iter().map(|&body| body == ABSENT).collect();
        let mut named = vec![false; self.nodes.len()];
        for &node in nodes {
            if let Some(named) = named.get_mut(node as usize) {
                *named = true;
                affected[node as usize] = true;
            }
        }
        let mut start = 0;
        for (node, &end) in self.use_ends.iter().enumerate() {
            let uses = &self.uses[start..end as usize];
            affected[node] |= (uses.iter()).any(|&used| named[(used & !REIFIED) as usize]);
            start = end as usize;
        }
        affected
    }

    /// The graph after a build that started with `replayed.base`. A node
    /// that the build did not reach keeps its uses: they are true of the
    /// body they were found in. Returns `None` once most nodes are such, so
    /// that the next build starts over.
    pub fn after(replayed: &Replayed) -> Option<Self> {
        let empty = Graph::default();
        let base = replayed.base.as_deref().unwrap_or(&empty);
        let nodes = base.nodes.len() + replayed.added.len();
        if nodes > 2 * replayed.nodes.len() + GROUP {
            return None;
        }
        let mut graph = Graph {
            nodes: [&base.nodes[..], &replayed.added].concat(),
            index: FxHashMap::default(),
            bodies: base.bodies.clone(),
            identities: base.identities.clone(),
            use_ends: Vec::with_capacity(nodes),
            uses: Vec::with_capacity(base.uses.len() + replayed.uses.len()),
            groups: base.groups.clone(),
        };
        graph.bodies.resize(nodes, ABSENT);
        let mut numbers: FxHashMap<[u8; 32], u32> =
            (graph.identities.iter().copied()).zip(0..).collect();
        let mut scanned: Vec<(u32, std::ops::Range<usize>)> =
            Vec::with_capacity(replayed.scanned.len());
        let mut start = 0;
        for &(node, body, end) in &replayed.scanned {
            graph.bodies[node as usize] = body.map_or(ABSENT, |body| {
                *numbers.entry(body).or_insert_with(|| {
                    graph.identities.push(body);
                    graph.identities.len() as u32 - 1
                })
            });
            scanned.push((node, start..end as usize));
            start = end as usize;
        }
        scanned.sort_unstable_by_key(|(node, _)| *node);
        let mut scanned = scanned.into_iter().peekable();
        for node in 0..nodes {
            if let Some((_, range)) = scanned.next_if(|(found, _)| *found as usize == node) {
                graph.uses.extend_from_slice(&replayed.uses[range]);
            } else if node < base.nodes.len() {
                let start = if node == 0 {
                    0
                } else {
                    base.use_ends[node - 1]
                };
                let range = start as usize..base.use_ends[node] as usize;
                graph.uses.extend_from_slice(&base.uses[range]);
            }
            graph.use_ends.push(graph.uses.len() as u32);
        }
        Some(graph)
    }

    /// Makes the graph ready for a collection in this process.
    pub fn index(&mut self) {
        self.index = self.nodes.iter().copied().zip(0..).collect();
    }

    /// The graph with the item numbers of another build of the program, and the
    /// new number of each node if some name an item which that build does not
    /// have. Those nodes are gone, and their number is [`ABSENT`].
    pub fn renumbered(
        &self,
        renumbering: Renumbering,
        workers: usize,
    ) -> Option<(Self, Option<Vec<u32>>)> {
        let removes = renumbering.removes_items();
        let mut groups = self.groups.clone();
        let stored = groups.last().map_or(0, |&(end, _)| end as usize);
        groups.extend(encode_nodes(stored, &self.nodes[stored..])?);
        let groups: Vec<(u32, &[u8])> = (groups.iter())
            .map(|(end, bytes)| (*end, &bytes[..]))
            .collect();
        let mut graph = Graph {
            nodes: decode_nodes(&groups, &renumbering.ids(), workers)?,
            index: FxHashMap::default(),
            bodies: self.bodies.clone(),
            identities: self.identities.clone(),
            use_ends: self.use_ends.clone(),
            uses: self.uses.clone(),
            groups: Vec::new(),
        };
        let numbers = removes.then(|| graph.remove_nodes());
        graph.index();
        (graph.index.len() == graph.nodes.len()).then_some((graph, numbers))
    }

    /// Drops the nodes that name an item which the program no longer has.
    /// A node that uses one has no known uses left.
    fn remove_nodes(&mut self) -> Vec<u32> {
        let mut known = FxHashMap::default();
        let mut next = 0;
        let numbers: Vec<u32> = (self.nodes.iter())
            .map(|node| {
                let removed = names_item(node, &|_, raw| raw == REMOVED, &mut known);
                let number = if removed { ABSENT } else { next };
                next += u32::from(!removed);
                number
            })
            .collect();
        let old = std::mem::take(self);
        self.identities = old.identities;
        let mut start = 0;
        for (node, &end) in old.use_ends.iter().enumerate() {
            let uses = &old.uses[start..end as usize];
            start = end as usize;
            if numbers[node] == ABSENT {
                continue;
            }
            let first = self.uses.len();
            self.uses.extend(uses.iter().filter_map(|&used| {
                let number = numbers[(used & !REIFIED) as usize];
                (number != ABSENT).then_some(number | (used & REIFIED))
            }));
            let complete = self.uses.len() - first == uses.len();
            self.bodies
                .push(if complete { old.bodies[node] } else { ABSENT });
            self.use_ends.push(self.uses.len() as u32);
            self.nodes.push(old.nodes[node]);
        }
        numbers
    }

    /// Forgets what the instances use that name one of `items`.
    pub fn forget(&mut self, items: &CrateItems) {
        let mut known = FxHashMap::default();
        let wanted = |kind, raw| items.contains(kind, raw);
        for (node, body) in self.nodes.iter().zip(&mut self.bodies) {
            if names_item(node, &wanted, &mut known) {
                *body = ABSENT;
            }
        }
    }

    /// Appends the graph to `out`. Nodes that came from a stored graph keep
    /// their bytes. Returns whether every type could be encoded.
    pub fn encode(&mut self, out: &mut Vec<u8>) -> bool {
        let stored = self.groups.last().map_or(0, |&(end, _)| end as usize);
        let Some(added) = encode_nodes(stored, &self.nodes[stored..]) else {
            return false;
        };
        self.groups.extend(added);
        let ends: Vec<u32> = self.groups.iter().map(|&(end, _)| end).collect();
        write_u32s(out, &ends);
        for (_, bytes) in &self.groups {
            write_bytes(out, bytes);
        }
        write_u32s(out, &self.bodies);
        write_bytes(out, self.identities.as_flattened());
        write_u32s(out, &self.use_ends);
        write_u32s(out, &self.uses);
        true
    }

    /// Reads a graph that [`Graph::encode`] wrote. The bytes name items by
    /// their number, so the graph is only for a program with the same items.
    pub fn decode(input: &mut &[u8], workers: usize) -> Option<Self> {
        let ends = read_u32s(input)?;
        let groups: Vec<(u32, &[u8])> = ends
            .iter()
            .map(|&end| Some((end, read_bytes(input)?)))
            .collect::<Option<_>>()?;
        let nodes = decode_nodes(&groups, &IdMap::default(), workers)?;
        let bodies = read_u32s(input)?;
        let (identities, rest) = read_bytes(input)?.as_chunks::<32>();
        let use_ends = read_u32s(input)?;
        let uses = read_u32s(input)?;
        let mut end = 0;
        let valid = rest.is_empty()
            && bodies.len() == nodes.len()
            && (bodies.iter()).all(|&body| body == ABSENT || (body as usize) < identities.len())
            && use_ends.len() == nodes.len()
            && use_ends.iter().all(|&next| {
                let ordered = end <= next && next as usize <= uses.len();
                end = next;
                ordered
            })
            && (uses.iter()).all(|&target| ((target & !REIFIED) as usize) < nodes.len());
        if !valid {
            return None;
        }
        let mut graph = Graph {
            nodes,
            index: FxHashMap::default(),
            bodies,
            identities: identities.to_vec(),
            use_ends,
            uses,
            groups: (groups.into_iter())
                .map(|(end, bytes)| (end, bytes.into()))
                .collect(),
        };
        graph.index();
        (graph.index.len() == graph.nodes.len()).then_some(graph)
    }
}

/// Whether the function or a type of an instance is an item, or names one, that
/// `wanted` holds for.
fn names_item(
    instance: &Instance,
    wanted: &impl Fn(IdKind, u32) -> bool,
    known: &mut FxHashMap<flux_ty::Ty, bool>,
) -> bool {
    wanted(IdKind::Function, instance.function.into_raw())
        || (instance.args.iter()).any(|&ty| flux_ty::names_item(ty, wanted, known))
}

/// Encodes the nodes from number `first` on, in groups.
fn encode_nodes(first: usize, nodes: &[Instance]) -> Option<Vec<(u32, Arc<[u8]>)>> {
    let mut end = first;
    let encode = |group: &[Instance]| {
        let mut e = Encoder::new();
        for instance in group {
            instance.encode(&mut e).ok()?;
        }
        end += group.len();
        Some((end as u32, e.into_bytes().into()))
    };
    nodes.chunks(GROUP).map(encode).collect()
}

/// Decodes the nodes of `groups` on `workers` threads.
fn decode_nodes(groups: &[(u32, &[u8])], ids: &IdMap, workers: usize) -> Option<Vec<Instance>> {
    let mut start = 0;
    let ranges: Vec<_> = groups
        .iter()
        .map(|&(end, _)| {
            let range = start as usize..end as usize;
            let ordered = start <= end;
            start = end;
            ordered.then_some(range)
        })
        .collect::<Option<_>>()?;
    let read = |group: usize| {
        let mut d = Decoder::with_ids(groups[group].1, ids.clone());
        let count = ranges[group].len();
        let mut nodes = Vec::with_capacity(count.min(GROUP));
        for _ in 0..count {
            nodes.push(Instance::decode(&mut d).ok()?);
        }
        d.finish().ok()?;
        Some(nodes)
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut read_here = Vec::new();
        loop {
            let group = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if group >= groups.len() {
                return read_here;
            }
            read_here.push((group, read(group)));
        }
    };
    let mut parts = std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers.min(groups.len()))
            .map_while(|_| {
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, work)
                    .ok()
            })
            .collect();
        let mut parts = work();
        for helper in helpers {
            parts.extend(helper.join().expect("instance graph reader panicked"));
        }
        parts
    });
    parts.sort_unstable_by_key(|(group, _)| *group);
    let mut nodes = Vec::with_capacity(start as usize);
    for (_, part) in parts {
        nodes.append(&mut part?);
    }
    Some(nodes)
}

impl Replayed {
    pub(super) fn new(base: Option<&Arc<Graph>>) -> Self {
        Self {
            base: base.cloned(),
            ..Self::default()
        }
    }

    pub(super) fn add(&mut self, instance: Instance) {
        self.added.push(instance);
    }

    pub(super) fn scanned(
        &mut self,
        node: u32,
        body: Option<[u8; 32]>,
        uses: impl Iterator<Item = u32>,
    ) {
        let start = self.uses.len();
        for target in uses {
            // A body often uses the same instance several times in a row.
            if self.uses[start..].last() != Some(&target) {
                self.uses.push(target);
            }
        }
        self.scanned.push((node, body, self.uses.len() as u32));
    }

    /// How many instances this build scanned.
    pub fn scans(&self) -> usize {
        self.scanned.len()
    }
}

/// Appends `bytes` after their length.
pub fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Appends `values` after their number.
pub fn write_u32s(out: &mut Vec<u8>, values: &[u32]) {
    out.extend_from_slice(&(values.len() as u64).to_le_bytes());
    out.extend(values.iter().flat_map(|value| value.to_le_bytes()));
}

/// Reads what [`write_bytes`] wrote.
pub fn read_bytes<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, rest) = input.split_first_chunk::<8>()?;
    let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
    let (bytes, rest) = rest.split_at_checked(len)?;
    *input = rest;
    Some(bytes)
}

/// Reads what [`write_u32s`] wrote.
pub fn read_u32s(input: &mut &[u8]) -> Option<Vec<u32>> {
    let (len, rest) = input.split_first_chunk::<8>()?;
    let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
    let (bytes, rest) = rest.split_at_checked(len.checked_mul(4)?)?;
    *input = rest;
    let (values, _) = bytes.as_chunks::<4>();
    Some(
        values
            .iter()
            .map(|&value| u32::from_le_bytes(value))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Collected, collect_all, collect_program};
    use super::*;

    const SOURCE: &str = "
        trait Shape { fn area(&self) -> u32; fn name(&self) -> u32 { 1 } }
        struct Square(u32);
        struct Circle(u32);
        impl Shape for Square { fn area(&self) -> u32 { side(self.0) } }
        impl Shape for Circle { fn area(&self) -> u32 { self.0 } }
        struct Guard(u32);
        impl Drop for Guard { fn drop(&mut self) { dropped(self.0); } }
        fn side(x: u32) -> u32 { x }
        fn dropped(x: u32) {}
        fn twice<T: Copy>(x: T) -> (T, T) { (x, x) }
        fn apply(f: fn(u32) -> u32, x: u32) -> u32 { f(x) }
        fn each<F: Fn(u32) -> u32>(f: F) -> u32 { f(1) }
        static TABLE: [fn(u32) -> u32; 1] = [side];
        fn first() -> u32 { FIRST }
        fn second() -> u32 { SECOND }
        fn main() { first(); second(); }";

    struct Program {
        hir: flux_hir::Hir,
        typed: flux_ty::TypedFile,
        mir: crate::FileMir,
        /// The text of each body, which stands for the hash of its MIR.
        bodies: Vec<(flux_intern::Symbol, [u8; 32])>,
    }

    fn program(first: &str, second: &str) -> Program {
        let text = SOURCE.replace("FIRST", first).replace("SECOND", second);
        let (_, _, hir) = flux_hir::lower_text("graph.rs", &text);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let identity = |text: &str| {
            let mut bytes = [0; 32];
            let length = text.len() as u8;
            bytes[0] = length;
            for (index, byte) in text.bytes().enumerate() {
                bytes[1 + index % 31] = bytes[1 + index % 31].rotate_left(3) ^ byte;
            }
            bytes
        };
        let bodies = vec![
            (flux_intern::Symbol::intern("first"), identity(first)),
            (flux_intern::Symbol::intern("second"), identity(second)),
        ];
        Program {
            hir,
            typed,
            mir,
            bodies,
        }
    }

    fn collect(program: &Program, graph: Option<&Arc<Graph>>, workers: usize) -> Collected {
        let Program {
            hir,
            typed,
            mir,
            bodies,
        } = program;
        let body = |instance: Instance| {
            let name = hir.items.functions[instance.function].name;
            let edited = bodies.iter().find(|(edited, _)| *edited == name);
            Some(edited.map_or([0; 32], |(_, body)| *body))
        };
        let replay = Replay { graph, body: &body };
        collect_program(hir, &typed.sigs, mir, workers, Some(replay)).unwrap()
    }

    /// The graph as the next build reads it.
    fn stored(collected: &Collected) -> Option<Arc<Graph>> {
        let mut graph = Graph::after(collected.replayed.as_ref().unwrap())?;
        let mut bytes = Vec::new();
        assert!(graph.encode(&mut bytes));
        let mut input = &bytes[..];
        let read = Graph::decode(&mut input, 2).unwrap();
        assert!(input.is_empty());
        assert_eq!(read.nodes, graph.nodes);
        Some(Arc::new(read))
    }

    #[test]
    fn a_replay_finds_what_a_scan_of_every_instance_finds() {
        let bodies = [
            "side(1)",
            "twice(1u8); 0",
            "twice(1u16); twice(1u8); 0",
            "apply(side, 2)",
            "let guard = Guard(1); guard.0",
            "let shape: &dyn Shape = &Square(1); shape.area()",
            "let shape: &dyn Shape = &Circle(1); shape.area() + shape.name()",
            "let n = 3; each(|x| x + n)",
            "TABLE[0](1)",
            "0",
        ];
        for workers in [1, 4] {
            let mut last: Option<Arc<Graph>> = None;
            let mut second = bodies[0];
            for (step, first) in bodies.into_iter().cycle().take(25).enumerate() {
                // The closure and its function keep their numbers: an edit
                // that moves them changes the interface.
                let program = program(first, second);
                let full = collect_all(&program.hir, &program.typed.sigs, &program.mir, 1).unwrap();
                let replayed = collect(&program, last.as_ref(), workers);
                assert_eq!(replayed.instances, full.instances, "{first}; {second}");
                assert_eq!(replayed.reified, full.reified, "{first}; {second}");
                let found = replayed.replayed.as_ref().unwrap();
                assert_eq!(found.nodes.len(), full.instances.len());
                if last.is_some() {
                    assert!(found.scans() < full.instances.len(), "{first}; {second}");
                }
                last = stored(&replayed);
                let unchanged = collect(&program, last.as_ref(), workers);
                assert_eq!(unchanged.instances, full.instances);
                assert_eq!(unchanged.reified, full.reified);
                assert_eq!(unchanged.replayed.as_ref().unwrap().scans(), 0);
                if step % 3 == 0 {
                    second = first;
                }
            }
        }
    }

    #[test]
    fn an_unknown_body_is_scanned_again() {
        let program = program("side(1)", "0");
        let last = stored(&collect(&program, None, 1)).unwrap();
        let body = |_: Instance| None;
        let replay = Replay {
            graph: Some(&last),
            body: &body,
        };
        let Program {
            hir, typed, mir, ..
        } = &program;
        let collected = collect_program(hir, &typed.sigs, mir, 1, Some(replay)).unwrap();
        let replayed = collected.replayed.as_ref().unwrap();
        assert_eq!(replayed.scans(), collected.instances.len());
        // What was found without an identity cannot be taken either.
        let last = stored(&collected).unwrap();
        let again = collect(&program, Some(&last), 1);
        assert_eq!(again.replayed.unwrap().scans(), collected.instances.len());
    }

    #[test]
    fn damaged_graphs_are_not_read() {
        let program = program("twice(1u8); 0", "apply(side, 2)");
        let collected = collect(&program, None, 1);
        let mut graph = Graph::after(collected.replayed.as_ref().unwrap()).unwrap();
        let mut bytes = Vec::new();
        assert!(graph.encode(&mut bytes));
        for length in 0..bytes.len() {
            assert!(Graph::decode(&mut &bytes[..length], 1).is_none());
        }
        // No byte that differs makes the reader panic.
        for index in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[index] ^= 0x55;
            let _ = Graph::decode(&mut &damaged[..], 1);
        }
    }

    #[test]
    fn a_graph_that_holds_mostly_unused_nodes_is_dropped() {
        let program = program("side(1)", "0");
        let mut collected = collect(&program, None, 1);
        let replayed = collected.replayed.as_mut().unwrap();
        assert!(Graph::after(replayed).is_some());
        let instance = replayed.added[0];
        replayed
            .added
            .resize(2 * replayed.nodes.len() + GROUP + 1, instance);
        assert!(Graph::after(replayed).is_none());
    }
}
