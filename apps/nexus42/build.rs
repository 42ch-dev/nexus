use std::env;

#[path = "../../crates/nexus-wasm-host/wasm_target_probe.rs"]
mod wasm_target_probe;

fn main() {
    // V1.154 P2 T1: probe whether the wasm32-unknown-unknown target is
    // installed so the Connect compute interop tests (which install the
    // embedded `basic-combat` module into a hermetic `~/.nexus42/modules/`)
    // can be gated. Mirrors the probes in `nexus-wasm-host/build.rs` and
    // `nexus-spoke-adapter/build.rs` — the upstream cfg is per-crate and
    // does not propagate to dependents.
    println!("cargo::rustc-check-cfg=cfg(nexus42_no_wasm_target)");
    println!("cargo:rerun-if-env-changed=RUSTC");
    println!("cargo:rerun-if-changed=../../crates/nexus-wasm-host/wasm_target_probe.rs");
    // The requirement toggle must re-run this script when it changes (shell
    // env is otherwise not a build-script input).
    println!("cargo:rerun-if-env-changed=NEXUS42_REQUIRE_WASM_TARGET");

    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    // `rustup target add` rewrites this directory; without the watch, an
    // "absent" decision cached in an earlier build survives the install and
    // the gated tests stay skipped.
    println!(
        "cargo:rerun-if-changed={}",
        wasm_target_probe::sysroot_of(&rustc)
            .join("lib/rustlib")
            .display()
    );

    if !wasm_target_probe::wasm_target_installed(&rustc) {
        // V249 QC3-F002: the retained-compute smoke half is compiled out under
        // this cfg. A job that owns that proof must not stay green without it,
        // so an explicit requirement turns the silent skip into a named build
        // failure (CI sets this on the Connect runtime job).
        assert!(
            env::var_os("NEXUS42_REQUIRE_WASM_TARGET").is_none(),
            "nexus42: NEXUS42_REQUIRE_WASM_TARGET is set but the \
             wasm32-unknown-unknown target is not installed; the retained-compute \
             smoke half would be silently skipped. Install it with: \
             rustup target add wasm32-unknown-unknown"
        );
        println!(
            "cargo:warning=nexus42: wasm32-unknown-unknown target not found; \
             skipping embedded-module compute interop tests. Install the target with: \
             rustup target add wasm32-unknown-unknown"
        );
        println!("cargo:rustc-cfg=nexus42_no_wasm_target");
    }
}
