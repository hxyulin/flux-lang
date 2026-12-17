//! What a build of a whole program keeps of each lowered instance, so that
//! the next build lowers only the instances whose inputs changed.
//!
//! Without optimization, lowering an instance of a whole program reads its
//! own MIR body, the bodies of the closures that its generic arguments name,
//! and the program's items, signatures and constants. It also reads whether
//! it and what it uses are reified, because that picks a calling convention.
//! The caller hashes the configuration into an environment, gives the items,
//! signatures and constants as each crate's [`CrateRows`], and identifies the
//! bodies an instance is made from.
//!
//! A [`Generation`] holds, for each instance of one build, the entries of
//! its functions in the build's [`Table`] and of the generated functions and
//! the data they reach. A later build with the same environment and rows gives
//! an unchanged instance those entries and no body; see [`crate::summary`].
//! Items that only one of the builds has do not matter to the others, but they
//! change the numbers that instances are known by. If an item differs, the
//! instances are lowered again that name a crate which it can affect; see
//! [`compare`]. A long-lived process keeps the generation in memory, and any other build
//! reads and writes it through its caller.
//!
//! Its [`Links`] hold the graph of what each instance uses, which depends on
//! the same inputs. The next build collects its instances from that graph and
//! scans only the changed bodies. An instance known from there also keeps its
//! place in the generation, without its symbol being made again, unless an
//! instance it uses became reified or is no longer.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flux_hir::flib::{CrateItems, CrateRows, compare};
use flux_mir::mono::graph::{Graph, Replay};
use flux_mir::mono::graph::{read_bytes, read_u32s, write_bytes, write_u32s};
use flux_mir::mono::{Collected, Instance};

use crate::summary::{ABSENT, Strings, Table};

/// What lets [`crate::lower_program`] skip the unchanged instances of an
/// earlier build.
pub struct ProgramReuse<'a> {
    /// Names the program among the others this process builds.
    pub program: [u8; 32],
    /// Everything an instance reads besides its own body and the items of the
    /// crates in `rows`.
    pub environment: [u8; 32],
    /// The items of the crates after the built-in ones, in crate order.
    pub rows: &'a [CrateRows],
    /// The first number of each kind of item in `rows`.
    pub first_rows: [u32; 4],
    /// The identity of the bodies an instance is made from: [`COVERED`] when
    /// the environment covers them, or `None` when it is unknown and the
    /// instance must be lowered again.
    pub body: &'a (dyn Fn(Instance) -> Option<[u8; 32]> + Sync),
    /// What the last build stored, if it is still there. A process that
    /// [`enable`]d reuse keeps it in memory and does not ask.
    pub stored: &'a (dyn Fn() -> Option<StoredSummaries> + Sync),
    /// The fewest instances a program has to have: a smaller one compiles
    /// as one module, which needs every body.
    pub min_instances: usize,
    /// Lower every instance, whatever the last build kept.
    pub fresh: bool,
    /// Also collect the instances without the last build's graph, and compare.
    pub verify: bool,
}

/// What [`crate::SummaryRecord::keep`] gave an earlier build to store. It
/// can be read before this build knows its own environment.
#[derive(Clone)]
pub struct StoredSummaries(Arc<Generation>);

impl StoredSummaries {
    /// `None` if `bytes` are not what this compiler writes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        Generation::decode(bytes, 0).map(|generation| Self(Arc::new(generation)))
    }
}

/// The identity of an instance whose bodies the environment covers.
pub const COVERED: [u8; 32] = [0; 32];

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Monotonic sequence assigned to each build so an older build's background
/// store thread can never overwrite a newer build's cache entry.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The latest generation of each program, most recently built last.
static PROGRAMS: Mutex<Vec<([u8; 32], Arc<Generation>)>> = Mutex::new(Vec::new());

/// How many programs keep their instances. A build script is a program too.
const PROGRAMS_KEPT: usize = 4;

/// Keeps the summaries of lowered programs in this process for its later
/// builds.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// What one build of a program lowered.
pub(crate) struct Generation {
    sequence: u64,
    /// The [`ProgramReuse::environment`] of the build.
    program_environment: [u8; 32],
    /// The same with the reified instances.
    environment: [u8; 32],
    /// The [`ProgramReuse::rows`] of the build.
    rows: Vec<CrateRows>,
    links: Option<Arc<Links>>,
    pub(crate) table: Arc<Table>,
    /// A hash of each instance's symbol, ascending.
    keys: Vec<u64>,
    names: Strings,
    bodies: Vec<[u8; 32]>,
    /// The entries of an instance's function and of its pointer wrapper.
    functions: Vec<[u32; 2]>,
    /// The entries of the generated functions and the data that an
    /// instance's functions reach without passing another instance.
    made_ends: Vec<u32>,
    made: Vec<u32>,
    /// The table's names, of definitions and declarations, in order of their
    /// hashes.
    by_name: Vec<u32>,
}

/// What ties a generation to the graph of its program's instances.
pub(super) struct Links {
    graph: Arc<Graph>,
    /// The nodes whose address is taken, ascending.
    reified: Vec<u32>,
    /// The generation's instance of each node, or [`ABSENT`].
    instances: Vec<u32>,
}

/// The symbol of an instance, or the instance of the last generation that
/// has it.
pub(crate) enum InstanceName {
    Made(String),
    Kept(u32),
}

/// An instance of the build that [`Recorder::record`] describes.
pub(crate) struct Recorded {
    pub(crate) name: InstanceName,
    /// Its node in the build's graph, or [`ABSENT`].
    pub(crate) node: u32,
    pub(crate) body: [u8; 32],
    /// The module symbols of its functions.
    pub(crate) functions: [u32; 2],
}

fn key(symbol: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    symbol.hash(&mut hasher);
    hasher.finish()
}

impl Generation {
    /// The instance named `symbol`, if its body is `body`.
    fn find(&self, symbol: &str, body: [u8; 32]) -> Option<usize> {
        let key = key(symbol);
        let first = self.keys.partition_point(|&other| other < key);
        (first..self.keys.len())
            .take_while(|&instance| self.keys[instance] == key)
            .find(|&instance| self.names.get(instance) == symbol)
            .filter(|&instance| self.bodies[instance] == body)
    }

    /// The table's definition or declaration named `name`.
    pub(crate) fn named(&self, name: &str) -> Option<usize> {
        let names = &self.table.names;
        let hash = key(name);
        let first = (self.by_name).partition_point(|&other| key(names.get(other as usize)) < hash);
        (self.by_name[first..].iter())
            .map(|&other| names.get(other as usize))
            .take_while(|other| key(other) == hash)
            .position(|other| other == name)
            .map(|index| self.by_name[first + index] as usize)
    }

    /// The entries of an instance's functions.
    pub(crate) fn functions(&self, instance: usize) -> impl Iterator<Item = u32> {
        self.functions[instance]
            .into_iter()
            .filter(|&entry| entry != ABSENT)
    }

    /// The entries of what an instance's functions reach.
    pub(crate) fn made(&self, instance: usize) -> &[u32] {
        let start = match instance {
            0 => 0,
            _ => self.made_ends[instance - 1] as usize,
        };
        &self.made[start..self.made_ends[instance] as usize]
    }

    /// `instances` of a build whose definitions are `table`'s. A definition
    /// in `boundary` is made anew by every build: an instance's function,
    /// the entry point or a static.
    fn new(
        sequence: u64,
        (program_environment, environment): ([u8; 32], [u8; 32]),
        table: Table,
        instances: Vec<Recorded>,
        boundary: &[bool],
        previous: Option<&Generation>,
        links: Option<(Arc<Graph>, Vec<u32>)>,
    ) -> Self {
        let kept = |instance: u32| {
            let previous = previous.expect("a kept instance has a previous generation");
            (previous, instance as usize)
        };
        let mut keyed: Vec<(u64, usize)> = instances
            .iter()
            .enumerate()
            .map(|(index, instance)| {
                let key = match &instance.name {
                    InstanceName::Made(symbol) => key(symbol),
                    &InstanceName::Kept(instance) => {
                        let (previous, instance) = kept(instance);
                        previous.keys[instance]
                    }
                };
                (key, index)
            })
            .collect();
        keyed.sort_unstable();
        let definitions = table.definitions();
        let mut links = links.map(|(graph, reified)| Links {
            instances: vec![ABSENT; graph.nodes()],
            graph,
            reified,
        });
        let mut generation = Generation {
            sequence,
            program_environment,
            environment,
            rows: Vec::new(),
            links: None,
            table: Arc::new(Table::default()),
            keys: Vec::with_capacity(instances.len()),
            names: Strings::default(),
            bodies: Vec::with_capacity(instances.len()),
            functions: Vec::with_capacity(instances.len()),
            made_ends: Vec::with_capacity(instances.len()),
            made: Vec::new(),
            by_name: Vec::new(),
        };
        let mut names: Vec<(u64, u32)> = (0..table.names.len() as u32)
            .map(|name| (key(table.names.get(name as usize)), name))
            .collect();
        names.sort_unstable();
        generation.by_name = names.into_iter().map(|(_, name)| name).collect();
        // The instance that last reached each definition.
        let mut reached = vec![ABSENT; definitions];
        let mut pending = Vec::new();
        for (key, index) in keyed {
            let instance = &instances[index];
            if let Some(links) = &mut links
                && let Some(link) = links.instances.get_mut(instance.node as usize)
            {
                *link = generation.keys.len() as u32;
            }
            generation.keys.push(key);
            generation.names.push(match &instance.name {
                InstanceName::Made(symbol) => symbol,
                &InstanceName::Kept(instance) => {
                    let (previous, instance) = kept(instance);
                    previous.names.get(instance)
                }
            });
            generation.bodies.push(instance.body);
            generation.functions.push(instance.functions);
            let first = generation.made.len();
            pending.extend(instance.functions.into_iter().filter(|&f| f != ABSENT));
            while let Some(symbol) = pending.pop() {
                for &target in table.references(symbol as usize) {
                    let target = target as usize;
                    if target < definitions && !boundary[target] && reached[target] != index as u32
                    {
                        reached[target] = index as u32;
                        generation.made.push(target as u32);
                        pending.push(target as u32);
                    }
                }
            }
            generation.made[first..].sort_unstable();
            generation.made_ends.push(generation.made.len() as u32);
        }
        generation.table = Arc::new(table);
        generation.links = links.map(Arc::new);
        generation
    }

    fn encode(&mut self) -> Vec<u8> {
        let mut graph = Vec::new();
        if let Some(links) = self.links.as_mut().and_then(Arc::get_mut)
            && let Some(nodes) = Arc::get_mut(&mut links.graph)
            && nodes.encode(&mut graph)
        {
            write_u32s(&mut graph, &links.reified);
            write_u32s(&mut graph, &links.instances);
        } else {
            graph.clear();
        }
        let table = &*self.table;
        let mut out = Vec::with_capacity(
            table.names.text.len()
                + self.names.text.len()
                + 80 * table.definitions()
                + 4 * (table.references.len() + self.made.len())
                + 60 * self.keys.len()
                + (self.rows.iter())
                    .map(|rows| rows.as_bytes().len() + 8)
                    .sum::<usize>()
                + graph.len(),
        );
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.program_environment);
        out.extend_from_slice(&self.environment);
        out.extend_from_slice(&(self.rows.len() as u64).to_le_bytes());
        for rows in &self.rows {
            write_bytes(&mut out, rows.as_bytes());
        }
        write_bytes(&mut out, &graph);
        for strings in [&table.names, &self.names] {
            write_u32s(&mut out, &strings.ends);
            write_bytes(&mut out, strings.text.as_bytes());
        }
        write_bytes(&mut out, &table.flags);
        write_u32s(&mut out, &table.weights);
        write_bytes(&mut out, table.hashes.as_flattened());
        write_bytes(&mut out, table.declarations.as_flattened());
        write_u32s(&mut out, &table.reference_ends);
        write_u32s(&mut out, &table.references);
        write_bytes(&mut out, self.bodies.as_flattened());
        write_u32s(&mut out, self.functions.as_flattened());
        write_u32s(&mut out, &self.made_ends);
        write_u32s(&mut out, &self.made);
        write_u32s(&mut out, &self.by_name);
        out
    }

    /// The generation that [`Generation::encode`] wrote. The symbol hashes
    /// are not stored: another build of the compiler may hash differently.
    fn decode(bytes: &[u8], sequence: u64) -> Option<Self> {
        let input = bytes.strip_prefix(MAGIC)?;
        let (program_environment, input) = input.split_first_chunk::<32>()?;
        let (environment, mut input) = input.split_first_chunk::<32>()?;
        let (crates, rest) = input.split_first_chunk::<8>()?;
        input = rest;
        let rows = (0..u64::from_le_bytes(*crates))
            .map(|_| CrateRows::from_bytes(read_bytes(&mut input)?))
            .collect::<Option<_>>()?;
        let graph = read_bytes(&mut input)?;
        let workers = crate::workers::limit().get();
        let (links, generation) = crate::workers::join(
            || Links::decode(graph, workers),
            || Self::decode_table(input, sequence),
        );
        let mut generation = generation?;
        generation.program_environment = *program_environment;
        generation.environment = *environment;
        generation.rows = rows;
        // Without a graph the next build scans every instance.
        let instances = generation.keys.len();
        let fit = links.filter(|links| {
            links.instances.len() == links.graph.nodes()
                && (links.instances.iter())
                    .all(|&instance| instance == ABSENT || (instance as usize) < instances)
        });
        generation.links = fit.map(Arc::new);
        Some(generation)
    }

    fn decode_table(mut input: &[u8], sequence: u64) -> Option<Self> {
        let mut strings = || {
            Some(Strings {
                ends: read_u32s(&mut input)?,
                text: std::str::from_utf8(read_bytes(&mut input)?).ok()?.into(),
            })
        };
        let (symbols, names) = (strings()?, strings()?);
        let table = Table {
            names: symbols,
            flags: read_bytes(&mut input)?.to_vec(),
            weights: read_u32s(&mut input)?,
            hashes: read_hashes(&mut input)?,
            declarations: read_hashes(&mut input)?,
            reference_ends: read_u32s(&mut input)?,
            references: read_u32s(&mut input)?,
        };
        let bodies = read_hashes(&mut input)?;
        let pairs = read_u32s(&mut input)?;
        let (functions, rest) = pairs.as_chunks::<2>();
        let functions = functions.to_vec();
        if !rest.is_empty() {
            return None;
        }
        let made_ends = read_u32s(&mut input)?;
        let made = read_u32s(&mut input)?;
        let by_name = read_u32s(&mut input)?;
        let instances = names.len();
        let definitions = table.definitions();
        let defined = |&entry: &u32| (entry as usize) < definitions;
        let mut start = 0;
        let valid = input.is_empty()
            && table.is_valid()
            && names.is_valid()
            && bodies.len() == instances
            && functions.len() == instances
            && made_ends.len() == instances
            && functions
                .iter()
                .all(|[first, second]| defined(first) && (*second == ABSENT || defined(second)))
            && made_ends.iter().all(|&end| {
                let ordered = start <= end && end as usize <= made.len();
                start = end;
                ordered
            })
            && made.iter().all(defined)
            && by_name.len() == table.names.len()
            && by_name
                .iter()
                .all(|&name| (name as usize) < table.names.len());
        if !valid {
            return None;
        }
        let keys: Vec<u64> = (0..instances).map(|index| key(names.get(index))).collect();
        // A file written by this compiler is in key order already.
        if !keys.is_sorted() {
            return None;
        }
        Some(Generation {
            sequence,
            program_environment: [0; 32],
            environment: [0; 32],
            rows: Vec::new(),
            links: None,
            table: Arc::new(table),
            keys,
            names,
            bodies,
            functions,
            made_ends,
            made,
            by_name,
        })
    }
}

impl Links {
    fn decode(mut input: &[u8], workers: usize) -> Option<Self> {
        let graph = Arc::new(Graph::decode(&mut input, workers)?);
        let reified = read_u32s(&mut input)?;
        let instances = read_u32s(&mut input)?;
        input.is_empty().then_some(Links {
            graph,
            reified,
            instances,
        })
    }

    /// The links for a build that numbers the program's items differently, and
    /// in which instances that name one of `affected` may be different.
    fn renumbered(
        &self,
        renumbering: Option<flux_hir::flib::Renumbering>,
        affected: &CrateItems,
    ) -> Option<Self> {
        let workers = crate::workers::limit().get();
        let (mut graph, numbers) = match renumbering {
            Some(renumbering) => self.graph.renumbered(renumbering, workers)?,
            None => (self.graph.as_ref().clone(), None),
        };
        if !affected.is_empty() {
            graph.forget(affected);
        }
        let (mut reified, mut instances) = (self.reified.clone(), self.instances.clone());
        if let Some(numbers) = numbers {
            reified.retain_mut(|node| {
                *node = numbers[*node as usize];
                *node != ABSENT
            });
            instances = (instances.into_iter().zip(numbers))
                .filter(|&(_, number)| number != ABSENT)
                .map(|(instance, _)| instance)
                .collect();
        }
        Some(Self {
            graph: Arc::new(graph),
            reified,
            instances,
        })
    }
}

const MAGIC: &[u8] = b"flux-lowering-summaries-v4\n";

fn read_hashes(input: &mut &[u8]) -> Option<Vec<[u8; 32]>> {
    let (hashes, rest) = read_bytes(input)?.as_chunks::<32>();
    rest.is_empty().then(|| hashes.to_vec())
}

/// The program's last build, as this one numbers the items.
#[derive(Clone)]
pub(super) struct Last {
    generation: Arc<Generation>,
    links: Option<Arc<Links>>,
    /// Whether the graph lacks what some instances used, because an item that
    /// they may read changed.
    forgets: bool,
}

/// The program's last build, if it was for the same environment and its items
/// can be compared.
pub(super) fn last(reuse: &ProgramReuse<'_>) -> Option<Last> {
    let generation = if !enabled() {
        let StoredSummaries(last) = (reuse.stored)()?;
        (last.program_environment == reuse.environment).then_some(last)?
    } else {
        let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        let (_, last) = programs.iter().find(|(program, generation)| {
            *program == reuse.program && generation.program_environment == reuse.environment
        })?;
        Arc::clone(last)
    };
    let compared = compare(reuse.first_rows, &generation.rows, reuse.rows)?;
    let forgets = !compared.affected.is_empty();
    let links = if forgets || compared.renumbering.is_some() {
        let links = generation.links.as_ref()?;
        let links = links.renumbered(compared.renumbering, &compared.affected)?;
        Some(Arc::new(links))
    } else {
        generation.links.clone()
    };
    Some(Last {
        generation,
        links,
        forgets,
    })
}

/// What the collection of a program's instances takes from `last`.
pub(super) fn replay<'a>(reuse: &ProgramReuse<'a>, last: Option<&'a Last>) -> Replay<'a> {
    Replay {
        graph: last.and_then(|last| Some(&last.links.as_ref()?.graph)),
        body: reuse.body,
    }
}

/// One build's view of the last build's generation.
pub(super) struct Session<'a> {
    body: &'a (dyn Fn(Instance) -> Option<[u8; 32]> + Sync),
    pub(super) previous: Option<Arc<Generation>>,
    links: Option<Arc<Links>>,
    /// The nodes that use an instance whose convention changed since the last
    /// build, or may read a changed item. Empty if there are none.
    affected: Vec<bool>,
    reused: AtomicUsize,
}

/// Stores the generation of the build a [`Session`] served.
pub(crate) struct Recorder {
    sequence: u64,
    program: [u8; 32],
    program_environment: [u8; 32],
    environment: [u8; 32],
    rows: Vec<CrateRows>,
    previous: Option<Arc<Generation>>,
}

/// Receives the encoded summaries of a build outside a long-lived process.
pub type StoreSummaries = Box<dyn FnOnce(Vec<u8>) + Send>;

/// What only one of two ascending lists has.
fn differences(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut a, mut b) = (a.iter().peekable(), b.iter().peekable());
    let mut found = Vec::new();
    loop {
        let only = match (a.peek(), b.peek()) {
            (None, None) => return found,
            (Some(x), Some(y)) if x == y => {
                a.next();
                b.next();
                continue;
            }
            (Some(x), y) if y.is_none_or(|y| x < y) => a.next(),
            _ => b.next(),
        };
        found.extend(only);
    }
}

impl<'a> Session<'a> {
    /// `last` is the build that the instances were `collected` with.
    /// `reified` gives the symbols of the reified instances.
    pub(super) fn start(
        reuse: &ProgramReuse<'a>,
        last: Option<Last>,
        collected: &Collected,
        reified: impl FnOnce() -> Vec<String>,
    ) -> (Self, Recorder) {
        let sequence = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        // The same nodes are the same instances.
        let toggled = last.as_ref().and_then(|last| {
            let (links, replayed) = last.links.as_ref().zip(collected.replayed.as_ref())?;
            Some((links, differences(&links.reified, &replayed.reified)))
        });
        let forgets = last.as_ref().is_some_and(|last| last.forgets);
        let affected = match &toggled {
            Some((links, toggled)) if forgets || !toggled.is_empty() => {
                links.graph.affected_by(toggled)
            }
            _ => Vec::new(),
        };
        let replayed = toggled.is_some();
        let same_reified = toggled
            .as_ref()
            .is_some_and(|(_, toggled)| toggled.is_empty());
        let same = last.as_ref().filter(|_| same_reified);
        let environment = match same {
            Some(last) => last.generation.environment,
            None => {
                let mut reified = reified();
                reified.sort_unstable();
                let mut key = Vec::with_capacity(64 + reified.len() * 64);
                key.extend_from_slice(b"flux-lowering-reuse-v2");
                key.extend_from_slice(&reuse.environment);
                for symbol in reified {
                    key.extend_from_slice(&(symbol.len() as u64).to_le_bytes());
                    key.extend_from_slice(symbol.as_bytes());
                }
                crate::digest::digest(&key)
            }
        };
        let last = last
            .filter(|last| replayed || !last.forgets && last.generation.environment == environment);
        let (previous, links) =
            last.map_or((None, None), |last| (Some(last.generation), last.links));
        let session = Session {
            body: reuse.body,
            previous: previous.clone(),
            links,
            affected,
            reused: AtomicUsize::new(0),
        };
        let recorder = Recorder {
            sequence,
            program: reuse.program,
            program_environment: reuse.environment,
            environment,
            rows: reuse.rows.to_vec(),
            previous,
        };
        (session, recorder)
    }

    /// The identity of the bodies `instance` is made from, if it is known.
    pub(super) fn body(&self, instance: Instance) -> Option<[u8; 32]> {
        (self.body)(instance)
    }

    /// The last build's instance named `symbol`, if its body is unchanged.
    pub(super) fn reusable(&self, symbol: &str, body: [u8; 32]) -> Option<usize> {
        if !self.affected.is_empty() {
            // The instance has no node to look up.
            return None;
        }
        let instance = self.previous.as_ref()?.find(symbol, body)?;
        self.reused.fetch_add(1, Ordering::Relaxed);
        Some(instance)
    }

    /// The last build's instance of a graph's `node`, if its body is
    /// unchanged.
    pub(super) fn linked(&self, node: u32, body: [u8; 32]) -> Option<usize> {
        let previous = self.previous.as_ref()?;
        if !self.affected.is_empty() && self.affected.get(node as usize) != Some(&false) {
            return None;
        }
        let instance = *self.links.as_ref()?.instances.get(node as usize)? as usize;
        if previous.bodies.get(instance)? != &body {
            return None;
        }
        self.reused.fetch_add(1, Ordering::Relaxed);
        Some(instance)
    }

    /// How many instances came from the last build.
    pub(super) fn reused(&self) -> usize {
        self.reused.load(Ordering::Relaxed)
    }
}

impl Recorder {
    /// Keeps this build's instances in place of the last build's. A
    /// long-lived process does not wait for it: until the new generation is
    /// stored, a later build of the program finds the old one or none, and
    /// lowers more. Any other build gets the thread that calls `store`, and
    /// has to wait for it before the process ends.
    pub(crate) fn record(
        self,
        table: Table,
        instances: Vec<Recorded>,
        collected: Arc<Collected>,
        boundary: Vec<bool>,
        store: StoreSummaries,
    ) -> Option<std::thread::JoinHandle<()>> {
        let Recorder {
            sequence,
            program,
            program_environment,
            environment,
            rows,
            previous,
        } = self;
        let memory = enabled();
        let work = move || {
            let links = collected.replayed.as_ref().and_then(|replayed| {
                let mut graph = Graph::after(replayed)?;
                if memory {
                    graph.index();
                }
                Some((Arc::new(graph), replayed.reified.clone()))
            });
            drop(collected);
            let mut generation = Generation::new(
                sequence,
                (program_environment, environment),
                table,
                instances,
                &boundary,
                previous.as_deref(),
                links,
            );
            generation.rows = rows;
            drop(previous);
            if memory {
                store_generation(program, Arc::new(generation));
            } else {
                store(generation.encode());
            }
        };
        // Without a thread, the next build lowers everything again.
        let thread = std::thread::Builder::new()
            .name("flux lowering summaries".into())
            .spawn(work)
            .ok();
        thread.filter(|_| !memory)
    }
}

fn store_generation(program: [u8; 32], generation: Arc<Generation>) {
    // Drop the old generations outside the lock.
    let _dropped = {
        let mut programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = programs.iter().position(|(key, _)| *key == program) {
            if programs[index].1.sequence >= generation.sequence {
                return;
            }
            let previous = programs.remove(index);
            programs.push((program, generation));
            let evicted = programs.len().saturating_sub(PROGRAMS_KEPT);
            let evicted: Vec<_> = programs.drain(..evicted).collect();
            (Some(previous), evicted)
        } else {
            programs.push((program, generation));
            let evicted = programs.len().saturating_sub(PROGRAMS_KEPT);
            let evicted: Vec<_> = programs.drain(..evicted).collect();
            (None, evicted)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty(sequence: u64, environment: [u8; 32]) -> Arc<Generation> {
        let environments = (environment, environment);
        let table = Table::default();
        let generation =
            Generation::new(sequence, environments, table, Vec::new(), &[], None, None);
        Arc::new(generation)
    }

    #[test]
    fn older_generation_does_not_overwrite_newer_generation() {
        let program = [0xAB; 32];
        let env_old = [0x11; 32];
        let env_new = [0x22; 32];
        let older = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let newer = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);

        // Simulate the newer build storing first, then the older build's thread arriving late.
        store_generation(program, empty(newer, env_new));
        store_generation(program, empty(older, env_old));

        let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        let stored = programs
            .iter()
            .find(|(key, _)| *key == program)
            .map(|(_, g)| (g.sequence, g.environment));
        assert_eq!(stored, Some((newer, env_new)));
    }

    /// Two instances share a generated function, which reaches a constant;
    /// a static and the other instance bound what each one made.
    fn sample() -> Generation {
        let mut table = Table::default();
        // 0 `a`, 1 `b`, 2 generated, 3 constant, 4 static; 5 is a declaration.
        for name in ["a", "b", "shim", "constant", "static", "abort"] {
            table.names.push(name);
        }
        table.flags = vec![0, 0, 0, crate::summary::DATA, crate::summary::DATA];
        table.weights = vec![3, 4, 1, 0, 0];
        table.hashes = (0..5).map(|index| [index; 32]).collect();
        table.declarations = (0..5).map(|index| [index + 8; 32]).collect();
        for references in [&[1, 2, 5][..], &[2, 4], &[3], &[], &[3]] {
            table.references.extend_from_slice(references);
            table.reference_ends.push(table.references.len() as u32);
        }
        let instance = |symbol: &str, function| Recorded {
            name: InstanceName::Made(symbol.to_owned()),
            node: ABSENT,
            body: [function as u8 + 1; 32],
            functions: [function, ABSENT],
        };
        let boundary = [true, true, false, false, true];
        let instances = vec![instance("a", 0), instance("b", 1)];
        let environments = ([9; 32], [10; 32]);
        Generation::new(7, environments, table, instances, &boundary, None, None)
    }

    #[test]
    fn an_instance_makes_what_its_functions_reach_before_another_instance() {
        let generation = sample();
        for (symbol, function) in [("a", 0u32), ("b", 1)] {
            let instance = generation.find(symbol, [function as u8 + 1; 32]).unwrap();
            assert_eq!(
                generation.functions(instance).collect::<Vec<_>>(),
                [function]
            );
            // The static's constant is the static's to make.
            assert_eq!(generation.made(instance), [2, 3]);
            assert!(generation.find(symbol, [0x55; 32]).is_none());
        }
        assert!(generation.find("c", [1; 32]).is_none());
    }

    #[test]
    fn a_stored_generation_reads_back_for_its_environment_only() {
        let decode = |bytes: &[u8]| Generation::decode(bytes, 1);
        let bytes = sample().encode();
        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
        let mut read = decode(&bytes).unwrap();
        assert_eq!(read.program_environment, [9; 32]);
        assert_eq!(read.environment, [10; 32]);
        assert_eq!(read.encode(), bytes);
        let instance = read.find("b", [2; 32]).unwrap();
        assert_eq!(read.made(instance), [2, 3]);
        assert_eq!(read.table.references(0), [1, 2, 5]);
        assert_eq!(read.table.names.get(5), "abort");
        assert_eq!(read.named("constant"), Some(3));
        assert_eq!(read.named("abort"), Some(5));
        assert_eq!(read.named("absent"), None);

        // A reference past the last name cannot come from this compiler.
        let mut broken = sample();
        Arc::get_mut(&mut broken.table).unwrap().references[0] = 6;
        assert!(decode(&broken.encode()).is_none());
    }
}
