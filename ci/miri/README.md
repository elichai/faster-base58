# Development Miri interpreter

This development CI interpreter checks AArch64 NEON paths that stock
`nightly-2026-11-29` Miri does not yet support (x86 AVX-512, IFMA and VBMI now
run on stock Miri in `miri_x86_avx512`). It does not enter the crate's build or
runtime dependencies. Keep its results separate from the stock Miri jobs.

`pins.json` binds the source revision, compiler, Cargo and reviewed patch. The
base is [elichai/miri at 52a3791566](https://github.com/elichai/miri/tree/52a3791566bfb72b99a59058527a3fcf6d38afa2).
The patch combines:

- The base commit already implements the original x86 shifts and permutations.
- Seven implementations from a maintainer patch:
  ARM rounded shift, two shift-and-insert forms, two table extensions, and two
  x86 IFMA operations. The original implementation snapshot hash is retained
  in `pins.json`.
- `llvm.aarch64.neon.shsub.v4i32`, needed by the NEON NTT. It uses
  widened signed subtraction and arithmetic right shift. Its tests cover signed
  extrema, negative odd differences and a 13 by 13 boundary grid. Native ARM
  execution agrees, and native assembly contains `shsub.4s`.

Miri and the patch are available under `MIT OR Apache-2.0`; copies of the Miri
licenses are included here.

The builder accepts a clean checkout at the pinned revision, the exact compiler
sysroot, and the pinned Cargo executable. It copies only tracked source into a
fresh directory, verifies and applies the patch there, and builds the driver and
wrapper. It installs nothing and does not edit the supplied checkout or any
global toolchain. `--prepare-only` validates the source and patch without a build.
`--offline` keeps Cargo offline when its dependencies are already cached.

CI installs the matching compiler into an isolated Rustup home with
`rustup-toolchain-install-master` at the version in `pins.json`. It requests the
`rust-src`, `rustc-dev` and `llvm-tools` components for the pinned compiler
commit. Cargo comes from the pinned ordinary nightly (`cargo_toolchain` in
`pins.json`). The builder fails when either compiler or Cargo reports a
different commit.

The interpreter build enables `stack-cache`, disables optional `native-lib`,
retains Miri's validation, and uses opt-level 1 with no debug info or incremental
compilation. This is sufficient for these Rust/SIMD checks; it makes no native
FFI or full-Miri-test-suite claim. `build.json` records commands, tool versions,
flags and artifact hashes. Free-space and deadline guards fail the build rather
than report a pass.

`coverage.json` names exact probes and actual kernel tests for both the stock
x86 AVX-512 job (`--toolchain`, including the narrower `--suite compact`
selection for `mul_ifma`) and the AArch64 development job (`--build-record`).
The runner uses strict provenance with an explicit alias model and seed, and
supports parallel per-test workers (`--jobs N`) after pre-building targets. It
rejects a zero-test or skipped-test result. The stock diagnostic remains
separate: the six AArch64 NEON probes still report unsupported operations.

The buffer suite retains its complete original sequence. Fourteen additional
ignored tests expose the same twelve lengths and two patterns independently.
The custom runner checks that all fourteen names exist, then executes each with
`--ignored --exact` in its own interpreter process. This bounds interpreter
state while keeping every backend, input, buffer-capacity and canary check.
The full sequential test remains available to the stock suite and direct runs.

These checks cover concrete executions, not complete input domains or native
x86 behavior. A custom job must pass independently; it must not relabel the
stock interpreter's unsupported operations as supported.

## Nextest comparison

The dispatch-only `Miri Nextest benchmark` workflow compares the selected
stock-Miri groups under `cargo miri test`, Nextest with two workers, and
Nextest with four workers. It retains the current required Miri jobs. Compare
the artifact's elapsed seconds and the job logs before changing those jobs:
Nextest uses a separate interpreter process per test and recompiles the test
crate for each invocation.
