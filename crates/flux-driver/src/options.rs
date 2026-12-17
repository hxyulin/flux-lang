//! Shared build configuration and crate output kinds.

use flux_syntax::PanicStrategy;

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrateType {
    Bin,
    Lib,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildOptions {
    pub optimize: bool,
    pub fast_build: bool,
    pub optimize_build_script: bool,
    pub timings: bool,
    pub debug_assertions: Option<bool>,
    pub panic_strategy: PanicStrategy,
    /// The profile's `codegen-units`, which bounds how many backend units a
    /// crate splits into. `None` keeps flux's default.
    pub codegen_units: Option<std::num::NonZeroUsize>,
    /// The profile's `lto`. The units of an optimized whole program then copy
    /// larger functions from each other, which takes longer.
    pub lto: bool,
    /// Whether the profile's `strip` removes local symbols from executables.
    /// `None` removes them from optimized ones.
    pub strip: Option<bool>,
    /// Write executables as JIT images, which fluxc runs under keel's JIT,
    /// instead of linking them.
    pub jit: bool,
}

impl BuildOptions {
    /// Whether `cfg(debug_assertions)` holds for the compiled crates.
    pub fn debug_assertions(&self) -> bool {
        self.debug_assertions.unwrap_or(!self.optimized())
    }

    pub fn optimized(&self) -> bool {
        self.optimize || self.fast_build || self.optimize_build_script
    }

    /// Whether the optimizer runs at its full tier, as in Cargo's release
    /// profile.
    pub fn release(&self) -> bool {
        self.optimize && !self.fast_build && !self.optimize_build_script
    }

    pub fn tier(&self) -> flux_codegen::OptimizationTier {
        if self.fast_build {
            flux_codegen::OptimizationTier::Fast
        } else if self.optimize {
            flux_codegen::OptimizationTier::Full
        } else {
            flux_codegen::OptimizationTier::None
        }
    }

    pub fn compact_debug(&self) -> bool {
        !self.optimized() && std::env::var_os("FLUX_EXPERIMENT_COMPACT_DEBUG").is_some()
    }

    pub fn object_options(&self) -> flux_codegen::ObjectOptions {
        flux_codegen::ObjectOptions {
            optimization: if self.fast_build {
                flux_codegen::ObjectOptimization::FastBuild
            } else if self.optimize_build_script {
                flux_codegen::ObjectOptimization::BuildScript
            } else if self.compact_debug() {
                flux_codegen::ObjectOptimization::CompactDebug
            } else {
                flux_codegen::ObjectOptimization::Tier(self.tier())
            },
            panic_strategy: self.panic_strategy,
        }
    }

    pub fn native_link(&self, native: &flux_codegen::NativeLink) -> flux_codegen::NativeLink {
        let mut native = native.clone();
        native.fold_identical = self.optimize;
        native.strip_symbols = self.strip.unwrap_or(self.optimize);
        if self.panic_strategy == PanicStrategy::Unwind {
            native.add_library(flux_hir::NativeLibrary {
                name: flux_intern::Symbol::intern("c++"),
                kind: flux_hir::NativeKind::Dylib,
            });
        }
        native
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.panic_strategy == PanicStrategy::Unwind
            && !cfg!(all(target_arch = "aarch64", target_os = "macos"))
        {
            return Err("panic=unwind is supported only for arm64 macOS".into());
        }
        Ok(())
    }

    pub fn profile_name(&self) -> &'static str {
        if self.fast_build {
            "fast"
        } else if self.optimize {
            "release"
        } else {
            "debug"
        }
    }
}
