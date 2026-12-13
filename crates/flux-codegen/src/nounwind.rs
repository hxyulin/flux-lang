//! Finds the functions of a module that cannot unwind, and turns the invokes
//! of them into calls.
//!
//! Under `panic=unwind`, lowering gives every call that MIR cleans up after a
//! landing pad. keel inlines neither into a function with a landing pad nor
//! at an invoke, and its `call-contracts` pass only reads `nounwind`; nothing
//! infers it. Most small generic functions cannot panic, so this removes most
//! landing pads before the optimizer runs.
//!
//! The result depends only on this module. A function in another module
//! unwinds unless its declaration says otherwise, so an object stays valid
//! when another one is rebuilt.
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{Block, EntityRef, Function, Inst, InstData, Module};

/// The function that re-raises an exception after cleanup.
const RESUME: &str = "_Unwind_Resume";

/// What a function is known to do before its callees are.
#[derive(Default, Clone)]
struct Summary {
    /// The declaration already says that no exception leaves this function.
    declared: bool,
    /// Another object may provide this symbol, so its body here says nothing.
    replaceable: bool,
    /// An exception can leave it.
    unwinds: bool,
    /// An invoke of it can enter its landing pad.
    lands: bool,
    /// It resumes an exception that reached a landing pad.
    resumes: bool,
}

/// Returns whether it changed `module`.
pub(crate) fn run(module: &mut Module) -> bool {
    let definitions: FxHashMap<&str, usize> = module
        .functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.name.as_str(), index))
        .collect();
    let mut summaries: Vec<Summary> = module
        .functions
        .iter()
        .map(|function| Summary {
            declared: function.attrs.nounwind,
            replaceable: !(function.local
                || function.attrs.noninterposable
                || function.attrs.no_semantic_interposition)
                || function.attrs.weak,
            ..Summary::default()
        })
        .collect();
    // For each function, the callers that unwind only if it does, and whether
    // each of them invokes it.
    let mut callers: Vec<Vec<(u32, bool)>> = vec![Vec::new(); module.functions.len()];
    for (caller, function) in module.functions.iter().enumerate() {
        if summaries[caller].replaceable && !summaries[caller].declared {
            summaries[caller].unwinds = true;
        }
        for (_, inst) in function.layout_insts() {
            let (callee, invoke) = match function.inst_data(inst) {
                InstData::Call { func, .. } | InstData::ReturnCall { func, .. } => (*func, false),
                InstData::Invoke { func, .. } => (*func, true),
                InstData::CallIndirect { .. } | InstData::ReturnCallIndirect { .. } => {
                    summaries[caller].unwinds = true;
                    continue;
                }
                _ => continue,
            };
            let declaration = function.callee(callee);
            if declaration.name == RESUME {
                summaries[caller].resumes = true;
                continue;
            }
            let escapes = match definitions.get(declaration.name.as_str()) {
                Some(&callee) if summaries[callee].declared => false,
                Some(&callee) if !summaries[callee].replaceable => {
                    callers[callee].push((caller as u32, invoke));
                    false
                }
                Some(_) => true,
                None => !declaration.attrs.nounwind,
            };
            if escapes {
                let summary = &mut summaries[caller];
                *(if invoke {
                    &mut summary.lands
                } else {
                    &mut summary.unwinds
                }) = true;
            }
        }
    }
    // A landing pad passes its exception on only through a resume.
    let mut pending = Vec::new();
    for (index, summary) in summaries.iter_mut().enumerate() {
        summary.unwinds |= summary.lands && summary.resumes;
        if summary.unwinds {
            pending.push(index);
        }
    }
    while let Some(callee) = pending.pop() {
        for &(caller, invoke) in &callers[callee] {
            let summary = &mut summaries[caller as usize];
            if summary.unwinds {
                continue;
            }
            summary.lands |= invoke;
            if !invoke || summary.resumes {
                summary.unwinds = true;
                pending.push(caller as usize);
            }
        }
    }
    // A declared function keeps what its declaration promises: one with a C
    // ABI stops a panic at its boundary.
    let quiet: Vec<bool> = summaries
        .iter()
        .map(|summary| summary.declared || !summary.unwinds)
        .collect();
    let quiet_names: FxHashSet<String> = module
        .functions
        .iter()
        .zip(&quiet)
        .filter(|&(_, &quiet)| quiet)
        .map(|(function, _)| function.name.clone())
        .collect();
    let mut changed = false;
    for (function, &quiet) in module.functions.iter_mut().zip(&quiet) {
        if quiet && !function.attrs.nounwind {
            function.attrs.nounwind = true;
            changed = true;
        }
        let stale: Vec<_> = function
            .callees()
            .filter(|(_, declaration)| {
                !declaration.attrs.nounwind && quiet_names.contains(&declaration.name)
            })
            .map(|(callee, declaration)| (callee, declaration.attrs.clone()))
            .collect();
        for (callee, mut attrs) in stale {
            attrs.nounwind = true;
            function.set_callee_attrs(callee, attrs);
            changed = true;
        }
        changed |= call_quiet_functions(function);
    }
    changed
}

/// Replaces each invoke of a function that cannot unwind with a call, then
/// removes the landing pads and cleanup that nothing reaches any more.
fn call_quiet_functions(function: &mut Function) -> bool {
    let invokes: Vec<Inst> = function
        .layout_insts()
        .filter_map(|(_, inst)| match function.inst_data(inst) {
            InstData::Invoke { func, .. } if function.callee(*func).attrs.nounwind => Some(inst),
            _ => None,
        })
        .collect();
    if invokes.is_empty() {
        return false;
    }
    for inst in invokes {
        let InstData::Invoke { func, args, dests } = function.inst_data(inst) else {
            unreachable!("collected as an invoke");
        };
        let call = InstData::Call {
            func: *func,
            args: args.clone(),
        };
        let normal = dests[0].clone();
        let block = function.inst_block(inst);
        let location = function.inst_loc(inst);
        *function.inst_data_mut(inst) = call;
        let jump = function.append_inst(block, InstData::Jump { dest: normal });
        function.set_inst_loc(jump, location);
    }
    remove_unreachable_blocks(function);
    if !function
        .layout_insts()
        .any(|(_, inst)| matches!(function.inst_data(inst), InstData::LandingPad { .. }))
    {
        function.personality = None;
    }
    true
}

/// Removes the blocks that no path from the entry reaches. The inliner counts
/// blocks, so cleanup that nothing enters must not stay behind.
pub(crate) fn remove_unreachable_blocks(function: &mut Function) {
    let dead = unreachable_blocks(function);
    function.remove_blocks(&dead);
}

fn unreachable_blocks(function: &Function) -> Vec<Block> {
    let mut reached = vec![false; function.num_blocks()];
    let mut pending: Vec<Block> = function.entry_block().into_iter().collect();
    while let Some(block) = pending.pop() {
        if std::mem::replace(&mut reached[block.index()], true) {
            continue;
        }
        if let Some(&last) = function.block_insts(block).last() {
            pending.extend(
                function
                    .inst_data(last)
                    .branch_dests()
                    .iter()
                    .map(|dest| dest.block),
            );
        }
    }
    function
        .blocks()
        .filter(|block| !reached[block.index()])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn optimized(source: &str) -> Module {
        let mut module = keel_ir::parse(source).unwrap();
        keel_ir::verify_module(&module).unwrap();
        run(&mut module);
        keel_ir::verify_module(&module).unwrap();
        module
    }

    fn function<'a>(module: &'a Module, name: &str) -> &'a Function {
        module.functions.iter().find(|f| f.name == name).unwrap()
    }

    const PRELUDE: &str = "decl @__gxx_personality_v0(i32, i32, i64, ptr, ptr) -> i32 nounwind\n\
        decl @_Unwind_Resume(ptr) noreturn\n\
        decl @panic() noreturn\n\
        decl @quiet() nounwind\n";

    /// A caller that cleans up after `callee` and resumes.
    fn cleaning_caller(name: &str, callee: &str) -> String {
        format!(
            "func @{name}() local personality @__gxx_personality_v0 {{\n\
             block0:\n invoke @{callee}(), block1, block2\n\
             block1:\n return\n\
             block2:\n v0, v1 = landingpad cleanup\n call @quiet()\n call @_Unwind_Resume(v0)\n trap\n}}\n"
        )
    }

    #[test]
    fn invoke_of_a_function_that_cannot_unwind_becomes_a_call() {
        let source = format!(
            "{PRELUDE}func @leaf() local {{\nblock0:\n call @quiet()\n return\n}}\n{}",
            cleaning_caller("caller", "leaf")
        );
        let module = optimized(&source);
        assert!(function(&module, "leaf").attrs.nounwind);
        let caller = function(&module, "caller");
        assert!(caller.attrs.nounwind);
        assert_eq!(caller.personality, None);
        let text = caller.to_string();
        assert!(
            !text.contains("invoke") && !text.contains("landingpad"),
            "{text}"
        );
        assert!(!text.contains("_Unwind_Resume("), "{text}");
    }

    #[test]
    fn invoke_of_a_function_that_can_panic_keeps_its_landing_pad() {
        let source = format!(
            "{PRELUDE}func @leaf() local {{\nblock0:\n call @panic()\n trap\n}}\n\
             func @middle() local {{\nblock0:\n call @leaf()\n return\n}}\n{}",
            cleaning_caller("caller", "middle")
        );
        let module = optimized(&source);
        for name in ["leaf", "middle", "caller"] {
            assert!(!function(&module, name).attrs.nounwind, "{name}");
        }
        let caller = function(&module, "caller");
        assert!(caller.personality.is_some());
        assert!(caller.to_string().contains("invoke @middle"));
    }

    #[test]
    fn a_catch_that_never_resumes_stops_the_exception() {
        let source = format!(
            "{PRELUDE}func @catcher() local personality @__gxx_personality_v0 {{\n\
             block0:\n invoke @panic(), block1, block2\n\
             block1:\n return\n\
             block2:\n v0, v1 = landingpad catch null\n return\n}}\n{}",
            cleaning_caller("caller", "catcher")
        );
        let module = optimized(&source);
        let catcher = function(&module, "catcher");
        assert!(catcher.attrs.nounwind);
        assert!(catcher.to_string().contains("invoke @panic"));
        assert_eq!(function(&module, "caller").personality, None);
    }

    #[test]
    fn indirect_calls_recursion_and_replaceable_bodies() {
        let source = format!(
            "{PRELUDE}func @indirect(ptr) local {{\nblock0(v0: ptr):\n call_indirect v0() : ()\n return\n}}\n\
             func @even() local {{\nblock0:\n call @odd()\n return\n}}\n\
             func @odd() local {{\nblock0:\n call @even()\n return\n}}\n\
             func @exported() {{\nblock0:\n return\n}}\n{}{}",
            cleaning_caller("calls_exported", "exported"),
            cleaning_caller("calls_even", "even"),
        );
        let module = optimized(&source);
        assert!(!function(&module, "indirect").attrs.nounwind);
        // Mutual recursion without a panic cannot unwind.
        assert!(function(&module, "even").attrs.nounwind);
        assert!(function(&module, "odd").attrs.nounwind);
        assert_eq!(function(&module, "calls_even").personality, None);
        // Another object may replace an exported definition.
        assert!(!function(&module, "exported").attrs.nounwind);
        assert!(function(&module, "calls_exported").personality.is_some());
    }
}
