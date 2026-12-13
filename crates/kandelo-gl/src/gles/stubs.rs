//! The GLES entry points the model does not implement yet.
//!
//! Ownership: every function `gl3.h` declares is defined, so a program
//! such as dEQP that links all of GLES 3.0 links against this library.
//! Each function here is generated from a list below with the header's
//! exact signature (the tests compare them). No function answers a
//! made-up value:
//!
//! - A GLES 2.0 function (none remain) writes `kandelo-gl: <function> not
//!   implemented` and ends the process with `abort()` when the calling
//!   thread has a live current context.
//! - A GLES 3.0 function does the same on an ES 3.0 context. On an ES 2.0
//!   context it records `GL_INVALID_OPERATION` and returns, so an ES 2.0
//!   program sees ES 2.0's behavior (the call is outside its API).
//!
//! The abort comes after the driver lock is released. With no current
//! context, or a lost one, a stub does nothing and returns zero or NULL,
//! as every GL call does then.
//!
//! A later change implements a function by moving it from its list to
//! `entry.rs`; `every_gl3_header_function_is_exported` keeps the lists and
//! the implemented functions together equal to the header.

#![allow(clippy::too_many_arguments)]
// The header's parameter names, kept for the signature comparison.
#![allow(non_snake_case)]

#[allow(unused_imports)]
use super::{
    GLbitfield, GLboolean, GLchar, GLenum, GLfloat, GLint, GLint64, GLintptr, GLsizei, GLsizeiptr, GLsync, GLubyte,
    GLuint, GLuint64, Global, Gpu,
};
use crate::egl::Proc;
#[allow(unused_imports)]
use core::ffi::c_void;

/// A GLES 2.0 call whose model is not implemented: it aborts if the
/// calling thread has a live current context, and otherwise returns.
pub fn unmodeled(g: &mut impl Gpu, function: &str) {
    // `with_context` takes and releases the lock; the abort comes after,
    // so nothing else in the process (an atexit handler, another thread's
    // report) spins on it.
    if super::with_context(g, |_, _| ()).is_some() {
        crate::not_implemented(function)
    }
}

/// A GLES 3.0 call whose model is not implemented: `GL_INVALID_OPERATION`
/// on an ES 2.0 context, an abort (after the lock is released) on a live
/// ES 3.0 context, and nothing without a live current context.
pub fn unmodeled_es3(g: &mut impl Gpu, function: &str) {
    let es3 = super::with_context(g, |c, _| super::require_es3(c));
    if es3 == Some(true) {
        crate::not_implemented(function)
    }
}

/// What a stub returns when it returns: zero, `GL_FALSE` or NULL.
pub trait StubReturn {
    fn none() -> Self;
}
macro_rules! zero_returns {
    ($($t:ty),*) => { $(impl StubReturn for $t { fn none() -> Self { 0 } })* };
}
zero_returns!(u8, u32, i32);
impl<T> StubReturn for *const T {
    fn none() -> Self {
        core::ptr::null()
    }
}
impl<T> StubReturn for *mut T {
    fn none() -> Self {
        core::ptr::null_mut()
    }
}
impl StubReturn for () {
    fn none() -> Self {}
}

macro_rules! stubs {
    ($unmodeled:ident, $names:ident, $lookup:ident, $signatures:ident;
     $(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($($arg: $ty),*) $(-> $ret)? {
                let _ = ($($arg,)*);
                $unmodeled(&mut Global, stringify!($name));
                StubReturn::none()
            }
        )*

        /// Every stub's name in this list.
        pub const $names: &[&str] = &[$(stringify!($name)),*];

        /// The address of the stub `name`, if this list has it.
        fn $lookup(name: &[u8]) -> Option<Proc> {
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
        pub(crate) const $signatures: &[(&str, &[&str], &str)] =
            &[$((stringify!($name), &[$(stringify!($ty)),*], stubs!(@ret $($ret)?))),*];
    };
    (@ret) => { "" };
    (@ret $ret:ty) => { stringify!($ret) };
}

/// The address of the stub `name`, if it is one.
pub(crate) fn lookup(name: &[u8]) -> Option<Proc> {
    lookup_es2(name).or_else(|| lookup_es3(name))
}

// The functions of `gl2.h` (GL_ES_VERSION_2_0) not implemented in
// `entry.rs`, in header order.
stubs! { unmodeled, STUB_NAMES, lookup_es2, STUB_SIGNATURES; }

// The functions `gl3.h` adds (GL_ES_VERSION_3_0) not implemented in
// `entry.rs`, in header order.
stubs! { unmodeled_es3, ES3_STUB_NAMES, lookup_es3, ES3_STUB_SIGNATURES; }
