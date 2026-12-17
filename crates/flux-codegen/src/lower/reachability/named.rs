//! The definitions of a library that its own code names.
//!
//! The full walk follows imported templates to learn which of the library's
//! functions an instance of theirs selects. A library that leaves those
//! instances to the executable gains little from that. Here, as in rustc,
//! every function of a trait implementation is a root, so foreign code can
//! reach nothing else unless the library names it.
use super::*;

pub(in crate::lower) fn library(hir: &Hir, mir: &FileMir, krate: CrateId) -> Roots {
    let items = &hir.items;
    let mut closures: FxHashMap<_, Vec<_>> = FxHashMap::default();
    for ((id, _), body) in &mir.closures {
        closures.entry(id.owner).or_default().push(body);
    }
    let mut named = Named {
        items,
        mir,
        krate,
        closures,
        functions: FxHashSet::default(),
        constants: FxHashSet::default(),
        types: FxHashSet::default(),
        work: Vec::new(),
    };
    for (id, function) in items.functions.iter() {
        if function.link_name.is_some() && !function.is_extern {
            named.function(id);
        }
    }
    for (id, konst) in items.consts.iter() {
        if konst.used || konst.export_symbol.is_some() {
            named.constant(id);
        }
    }
    named.public_bindings();
    for (_, imp) in items.impls.iter() {
        if !named.own(imp.module) {
            continue;
        }
        let root = |vis| imp.trait_.is_some() || vis == Visibility::Public;
        for &id in &imp.functions {
            if root(items.functions[id].loc.vis) {
                named.function(id);
            }
        }
        for &id in &imp.consts {
            if root(items.consts[id].loc.vis) {
                named.constant(id);
            }
        }
    }
    for (_, trait_) in items.traits.iter() {
        if named.own(trait_.loc.module) {
            trait_.functions.iter().for_each(|&id| named.function(id));
            trait_.consts.iter().for_each(|&id| named.constant(id));
        }
    }
    named.finish()
}

struct Named<'a> {
    items: &'a ItemTree,
    mir: &'a FileMir,
    krate: CrateId,
    closures: FxHashMap<ClosureOwner, Vec<&'a Body>>,
    functions: FxHashSet<FunctionId>,
    constants: FxHashSet<ConstId>,
    types: FxHashSet<Ty>,
    work: Vec<ClosureOwner>,
}

impl Named<'_> {
    fn own(&self, module: ModuleId) -> bool {
        self.items.modules[module].krate == self.krate
    }

    fn function(&mut self, id: FunctionId) {
        if self.own(self.items.functions[id].loc.module) && self.functions.insert(id) {
            self.work.push(ClosureOwner::Function(id));
        }
    }

    fn constant(&mut self, id: ConstId) {
        if self.own(self.items.consts[id].loc.module) && self.constants.insert(id) {
            self.work.push(ClosureOwner::Const(id));
        }
    }

    /// What other crates can write a path to.
    fn public_bindings(&mut self) {
        let mut modules = vec![self.items.module_of(self.krate)];
        let mut seen = FxHashSet::default();
        while let Some(module) = modules.pop() {
            if !self.own(module) || !seen.insert(module) {
                continue;
            }
            let scope = &self.items.def_map.scopes[module.index()];
            for binding in scope.types.values().chain(scope.values.values()) {
                if binding.vis != Visibility::Public {
                    continue;
                }
                match binding.def {
                    Def::Module(module) => modules.push(module),
                    Def::Function(id) => self.function(id),
                    Def::Const(id) | Def::Static(id) => self.constant(id),
                    _ => {}
                }
            }
        }
    }

    fn finish(mut self) -> Roots {
        while let Some(owner) = self.work.pop() {
            let body = match owner {
                ClosureOwner::Function(id) => self.mir.bodies.get(id),
                ClosureOwner::Const(id) => self.mir.consts.get(id),
            };
            for body in body
                .into_iter()
                .chain(self.closures.remove(&owner).into_iter().flatten())
            {
                self.body(body);
            }
        }
        let mut functions: Vec<_> = (self.functions.into_iter())
            .filter(|&id| !self.items.functions[id].is_extern)
            .collect();
        functions.sort_unstable();
        let mut statics: Vec<_> = (self.constants.into_iter())
            .filter(|&id| self.items.consts[id].is_static.is_some())
            .collect();
        statics.sort_unstable();
        Roots { functions, statics }
    }

    fn body(&mut self, body: &Body) {
        let effects = BodyEffects::collect(body);
        for ty in effects.function_item_types(body) {
            self.ty(ty);
        }
        for constant in &effects.constants {
            self.constant(constant.konst);
            self.arguments(constant.args);
        }
        for operation in &effects.operations {
            if let BodyEffect::Call(function, args) | BodyEffect::Pointer(function, args) =
                *operation
            {
                self.function(function);
                self.arguments(args);
            }
        }
        for value in &body.promoted {
            for definition in definitions(value) {
                match definition {
                    Definition::Function(instance) => {
                        self.function(instance.function);
                        self.arguments(instance.args);
                    }
                    Definition::Static(id) => self.constant(id),
                    // The functions of implementations are roots already.
                    Definition::Vtable { .. } => {}
                }
            }
        }
    }

    fn arguments(&mut self, args: flux_ty::GenericArgs) {
        args.iter().for_each(|&ty| self.ty(ty));
    }

    /// Finds the functions that are named as a type of their own.
    fn ty(&mut self, ty: Ty) {
        let mut pending = vec![ty];
        while let Some(ty) = pending.pop() {
            if !ty.has_function_items() || !self.types.insert(ty) {
                continue;
            }
            if let TyKind::FnDef(def) = ty.kind() {
                self.function(def.function);
            }
            pending.extend(ty.children());
        }
    }
}
