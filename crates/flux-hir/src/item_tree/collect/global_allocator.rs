//! Export the four allocation entry points for a selected global allocator.
use super::*;

impl Collector<'_> {
    pub(super) fn make_global_allocator(
        &mut self,
        ctx: Ctx,
        static_id: ConstId,
        name: Symbol,
        range: TextRange,
    ) {
        let krate = self.items.modules[ctx.module].krate;
        let alloc_symbol = Symbol::intern("__flux_global_alloc");
        if self.items.functions.iter().any(|(_, function)| {
            self.items.modules[function.loc.module].krate == krate
                && !function.is_extern
                && function.link_name == Some(alloc_symbol)
        }) {
            self.items.diagnostics.push(Diagnostic::new(
                range,
                "a global allocator is already defined in this crate",
            ));
            return;
        }
        let id = static_id.index();
        let core = format!("__flux_allocator_core_{id}");
        let allocator = format!("&r#{}", name.as_str().trim_start_matches("r#"));
        let mut source = format!("extern crate core as {core};\n");
        for (method, parameters, arguments, result) in [
            ("alloc", "size: usize, align: usize", "layout", " -> *mut u8"),
            ("alloc_zeroed", "size: usize, align: usize", "layout", " -> *mut u8"),
            ("dealloc", "ptr: *mut u8, size: usize, align: usize", "ptr, layout", ""),
            (
                "realloc",
                "ptr: *mut u8, size: usize, align: usize, new_size: usize",
                "ptr, layout, new_size",
                " -> *mut u8",
            ),
        ] {
            source.push_str(&format!(
                "#[unsafe(export_name = \"__flux_global_{method}\")]\n\
                 pub unsafe extern \"C\" fn __flux_allocator_{method}_{id}({parameters}){result} {{\n\
                     unsafe {{\n\
                         let layout = {core}::alloc::Layout::from_size_align_unchecked(size, align);\n\
                         {core}::alloc::GlobalAlloc::{method}({allocator}, {arguments})\n\
                     }}\n\
                 }}\n"
            ));
        }
        self.collect_generated_items(ctx, range, source);
    }
}
