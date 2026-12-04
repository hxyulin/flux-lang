use super::*;

impl Collector<'_> {
    pub(super) fn make_panic_handler(&mut self, ctx: Ctx, id: FunctionId, range: TextRange) {
        let krate = self.items.modules[ctx.module].krate;
        let handler = &self.items.functions[id];
        let symbol = Symbol::intern("__flux_dispatch_panic");
        let error = if !self.items.crates[krate.0 as usize].no_std {
            Some("a panic handler requires a no_std crate")
        } else if handler.owner.is_some()
            || !handler.has_body
            || handler.is_unsafe
            || handler.is_async
            || handler.is_const
            || handler.is_variadic
            || handler.is_naked
            || handler.abi != Abi::Rust
            || !handler.generics.params.is_empty()
        {
            Some("a panic handler must be a safe, non-generic Rust function")
        } else if self.items.functions.iter().any(|(_, function)| {
            self.items.modules[function.loc.module].krate == krate
                && !function.is_extern
                && function.link_name == Some(symbol)
        }) {
            Some("a panic handler is already defined in this crate")
        } else {
            None
        };
        if let Some(message) = error {
            self.items.diagnostics.push(Diagnostic::new(range, message));
            return;
        }
        let name = handler.name.as_str().trim_start_matches("r#");
        let id = id.index();
        let core = format!("__flux_panic_core_{id}");
        let source = format!(
            "extern crate core as {core};\n\
             #[unsafe(export_name = \"__flux_dispatch_panic\")]\n\
             pub unsafe extern \"C-unwind\" fn __flux_panic_handler_{id}(\
                __flux_info: *const {core}::panic::PanicInfo<'_>\
             ) -> ! {{\n\
                 let __flux_handle: fn(&{core}::panic::PanicInfo<'_>) -> ! = r#{name};\n\
                 __flux_handle(unsafe {{ &*__flux_info }})\n\
             }}\n"
        );
        self.collect_generated_items(ctx, range, source);
    }
}
