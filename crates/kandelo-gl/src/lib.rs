//! kandelo-gl: Kandelo's userspace EGL 1.5 and OpenGL ES 2.0 driver.
//!
//! Ownership: one wasm32 library defines both the EGL and the GLES entry
//! points a C program links against. It models EGL and GL state in process,
//! encodes `kgpu-stream` records into a heap command buffer, and reaches the
//! kernel only through `kgpu::Device` (the `kandelo.kgpu.v2` program extension) to create contexts, submit
//! and wait. See docs/plans/2026-11-27-rust-gpu-driver-design.md.
//!
//! Every GLES 2.0 and EGL 1.4 entry point is defined, so a program that
//! links all of them (dEQP) links (plan decision D3). A GL function whose
//! model is not implemented yet ends the process with `kandelo-gl:
//! <function> not implemented` (`gles::stubs`) rather than answering a
//! made-up value; EGL 1.4 functions all give their real answers.
//!
//! `build-archive.sh` builds it, and `scripts/build-musl.sh` installs it in
//! the SDK sysroot as `libEGL.a` and `libGLESv2.a`. The `kandelo-gl` package
//! builds it position-independent and links it as `libkandelo-gl.so.1`.
// WHY wasm32 only: the guest build supplies its own allocator and panic
// handler (sys.rs). A native build, such as CI's workspace check of the
// staticlib, has neither, so it links std, as the kernel crate does.
#![cfg_attr(all(target_arch = "wasm32", not(test)), no_std)]
// Per-thread EGL state (error, bound API, current context).
#![feature(thread_local)]
// libgbm's window hooks are `extern_weak` imports (slice 5 ruling G12).
#![cfg_attr(target_arch = "wasm32", feature(linkage))]

extern crate alloc;

pub mod egl;
pub mod gles;
pub mod drm;
pub mod kgpu;
mod sys;

pub use sys::{Errno, diag, enum_not_implemented, not_implemented};
