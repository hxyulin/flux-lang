//! Preserve Mach-O names outside Keel's assembly grammar.

use keel_ir::{DataItem, Module, section::SectionName};
use rustc_hash::{FxHashMap, FxHashSet};

struct Section {
    native: SectionName,
    temporary: SectionName,
}

#[derive(Default)]
pub(crate) struct Sections(Vec<Section>);

impl Sections {
    pub(crate) fn prepare(module: &mut Module) -> Self {
        let mut names = Vec::new();
        let functions = module.functions.iter().filter_map(|f| f.attrs.section);
        let mut next = 0;
        let mut sections = Vec::new();
        for native in functions.chain(module.data.iter().filter_map(|d| d.section)) {
            if names.contains(&native) {
                continue;
            }
            names.push(native);
        }
        for &native in &names {
            let Some((segment, name)) = native.as_str().split_once(',') else {
                continue;
            };
            if segment.is_empty()
                || name.is_empty()
                || segment.len() > 16
                || name.len() > 16
                || name.contains(',')
            {
                continue;
            }
            if matches!(segment, "__TEXT" | "__DATA")
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                continue;
            }
            let code = module
                .functions
                .iter()
                .any(|f| f.attrs.section == Some(native));
            let segment = if code { "__TEXT" } else { "__DATA" };
            let temporary = loop {
                let name = format!("{segment},__flux_s{next:x}");
                let section = SectionName::new(&name).expect("generated section name");
                next += 1;
                if !names.contains(&section) {
                    break section;
                }
            };
            sections.push(Section { native, temporary });
        }
        let sections = Self(sections);
        sections.rename(module, false);
        sections
    }

    fn rename(&self, module: &mut Module, restore: bool) {
        for section in &self.0 {
            let (from, to) = if restore {
                (section.temporary, section.native)
            } else {
                (section.native, section.temporary)
            };
            for name in module
                .functions
                .iter_mut()
                .map(|f| &mut f.attrs.section)
                .chain(module.data.iter_mut().map(|d| &mut d.section))
            {
                if *name == Some(from) {
                    *name = Some(to);
                }
            }
        }
    }

    pub(crate) fn restore(&self, module: &mut Module) {
        self.rename(module, true);
    }

    pub(crate) fn restore_assembly(&self, assembly: &mut keel_asm::Assembly) {
        for mapping in &self.0 {
            let (temporary_segment, temporary_name) = mapping
                .temporary
                .as_str()
                .split_once(',')
                .expect("temporary Mach-O section");
            let (segment, name) = mapping
                .native
                .as_str()
                .split_once(',')
                .expect("native Mach-O section");
            for section in &mut assembly.sections {
                if section.segment == temporary_segment && section.name == temporary_name {
                    section.segment = segment.into();
                    section.name = name.into();
                    break;
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Symbols(FxHashMap<String, String>);

impl Symbols {
    pub(crate) fn prepare(module: &mut Module) -> Self {
        let mut escaped: Vec<_> = module_symbols(module)
            .filter(|name| name.contains(['\r', '\n']) && !name.contains('\0'))
            .collect();
        if escaped.is_empty() {
            return Self::default();
        }
        escaped.sort_unstable();
        escaped.dedup();
        let names: FxHashSet<_> = module_symbols(module).collect();
        let mut next = 0;
        let forward: FxHashMap<_, _> = escaped
            .into_iter()
            .map(|native| {
                let temporary = loop {
                    let temporary = format!("__flux_macho_symbol_{next:x}");
                    next += 1;
                    if !names.contains(temporary.as_str()) {
                        break temporary;
                    }
                };
                (native.to_owned(), temporary)
            })
            .collect();
        Self::rename(module, &forward);
        Self(forward.into_iter().map(|(from, to)| (to, from)).collect())
    }

    fn rename(module: &mut Module, names: &FxHashMap<String, String>) {
        if names.is_empty() {
            return;
        }
        let lookup = |name: &str| names.get(name).cloned();
        let rename = |name: &mut String| {
            if let Some(new) = lookup(name) {
                *name = new;
            }
        };
        for decl in &mut module.decls {
            rename(&mut decl.name);
        }
        for data in &mut module.data {
            rename(&mut data.name);
            for item in data.init.iter_mut().flat_map(|init| &mut init.items) {
                if let DataItem::Ptr { symbol, .. } | DataItem::RttiName { symbol } = item {
                    rename(symbol);
                }
            }
        }
        for function in &mut module.functions {
            rename(&mut function.name);
            function.rename_symbols(lookup);
        }
    }

    pub(crate) fn restore(&self, module: &mut Module) {
        Self::rename(module, &self.0);
    }

    pub(crate) fn restore_assembly(&self, assembly: &mut keel_asm::Assembly) {
        if self.0.is_empty() {
            return;
        }
        let restore = |name: &mut String| {
            if let Some(native) = name.strip_prefix('_').and_then(|name| self.0.get(name)) {
                *name = format!("_{native}");
            }
        };
        for symbol in &mut assembly.symbols {
            restore(&mut symbol.name);
        }
        for relocation in &mut assembly.relocations {
            restore(&mut relocation.symbol);
            if let Some(symbol) = &mut relocation.subtract_symbol {
                restore(symbol);
            }
        }
    }
}

fn module_symbols(module: &Module) -> impl Iterator<Item = &str> {
    module
        .decls
        .iter()
        .map(|decl| decl.name.as_str())
        .chain(module.data.iter().flat_map(|data| {
            std::iter::once(data.name.as_str()).chain(
                data.init
                    .iter()
                    .flat_map(|init| init.items.iter())
                    .filter_map(|item| match item {
                        DataItem::Ptr { symbol, .. } | DataItem::RttiName { symbol } => {
                            Some(symbol.as_str())
                        }
                        _ => None,
                    }),
            )
        }))
        .chain(module.functions.iter().flat_map(|function| {
            std::iter::once(function.name.as_str())
                .chain(function.callees().map(|(_, callee)| callee.name.as_str()))
                .chain(function.data_symbols().map(|(_, name)| name))
                .chain(function.personality.as_deref())
        }))
}
