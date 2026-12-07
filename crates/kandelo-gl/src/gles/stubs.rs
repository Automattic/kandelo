//! The GLES 2.0 entry points the model does not implement yet.
//!
//! Ownership: plan decision D3 defines every function `gl2.h` declares,
//! so a program such as dEQP that links all of GLES 2.0 links against
//! this library. Each function here is generated from the list below
//! with the header's exact signature (the tests compare the two). With a
//! live current context it writes `kandelo-gl: <function> not
//! implemented` and ends the process with `abort()`, after releasing the
//! driver lock (plan ruling S7). It never answers a made-up value. With
//! no current context, or a lost one, it does nothing and returns zero,
//! as every GL call does then.
//!
//! A later task implements a function by moving it from this list to
//! `entry.rs`; `every_gl2_header_function_is_exported` keeps the two
//! lists together equal to the header.

#![allow(clippy::too_many_arguments)]

// Every GLES 2.0 function is implemented now (slice 4b Task 5): the list
// below is empty, so the types a stub's signature names are unused until a
// later header function joins it.
#[allow(unused_imports)]
use super::{GLenum, GLint, GLsizei, Global, Gpu};
use crate::egl::Proc;
#[allow(unused_imports)]
use core::ffi::c_void;

/// A GL call whose model is not implemented: it aborts if the calling
/// thread has a live current context, and otherwise returns.
pub fn unmodeled(g: &mut impl Gpu, function: &str) {
    // `with_context` takes and releases the lock; the abort comes after,
    // so nothing else in the process (an atexit handler, another thread's
    // report) spins on it.
    if super::with_context(g, |_, _| ()).is_some() {
        crate::not_implemented(function)
    }
}

macro_rules! stubs {
    ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($($arg: $ty),*) $(-> $ret)? {
                let _ = ($($arg,)*);
                unmodeled(&mut Global, stringify!($name));
                Default::default()
            }
        )*

        /// Every stub's name.
        pub const STUB_NAMES: &[&str] = &[$(stringify!($name)),*];

        /// The address of the stub `name`, if it is one.
        pub(crate) fn lookup(name: &[u8]) -> Option<Proc> {
            let _ = name;
            $(
                if name == stringify!($name).as_bytes() {
                    // SAFETY: a function pointer, returned as the generic
                    // pointer type the caller casts back (EGL 1.5 §3.11).
                    return Some(unsafe { core::mem::transmute::<*const (), Proc>($name as *const ()) });
                }
            )*
            None
        }

        /// Each stub's parameter types and return type (empty for none),
        /// as written above, for the header comparison.
        #[cfg(test)]
        pub(crate) const STUB_SIGNATURES: &[(&str, &[&str], &str)] =
            &[$((stringify!($name), &[$(stringify!($ty)),*], stubs!(@ret $($ret)?))),*];
    };
    (@ret) => { "" };
    (@ret $ret:ty) => { stringify!($ret) };
}

// The functions of `gl2.h` (GL_ES_VERSION_2_0) not implemented in
// `entry.rs`, in header order.
stubs! {}
