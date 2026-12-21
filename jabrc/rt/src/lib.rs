//! The runtime of native Jabr programs. `jabr run` links it into the toolchain and calls it
//! from JIT-compiled code; `jabr build` links it, as libjabr_rt.a, into standalone executables.
pub mod gc;
pub mod rt;
