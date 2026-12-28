//! Kandelo Rust guest fixture (P4): std::thread + std::sync.
//! Spawns worker threads that increment a shared counter under a Mutex,
//! joins them, and checks the deterministic total. Exercises
//! pthread_create->clone, futex-based Mutex, Arc, and thread TLS.
//! Also checks that a thread's end drops its thread-local values, that a
//! thread's name reaches the kernel, and that std reports the CPU count.
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static DROPPED: AtomicUsize = AtomicUsize::new(0);

struct CountsDrop;

impl Drop for CountsDrop {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

thread_local! {
    static EAGER: CountsDrop = const { CountsDrop };
    static LAZY: RefCell<Vec<CountsDrop>> = RefCell::new(Vec::new());
}

unsafe extern "C" {
    fn pthread_self() -> usize;
    fn pthread_getname_np(thread: usize, name: *mut u8, len: usize) -> i32;
}

fn check_thread_services() {
    let named = thread::Builder::new().name("a-long-thread-name".into());
    let name = named
        .spawn(|| {
            EAGER.with(|_| ());
            LAZY.with(|v| v.borrow_mut().extend([CountsDrop, CountsDrop]));
            assert_eq!(DROPPED.load(Ordering::SeqCst), 0);
            let mut name = [0; 16];
            // SAFETY: the buffer holds the 16 bytes the call asks for.
            assert_eq!(unsafe { pthread_getname_np(pthread_self(), name.as_mut_ptr(), 16) }, 0);
            name
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(DROPPED.load(Ordering::SeqCst), 3, "thread-local values dropped");
    // The kernel keeps 15 bytes of a name.
    assert_eq!(&name, b"a-long-thread-n\0");
    println!("CPUs = {}", thread::available_parallelism().unwrap());
}

fn main() {
    const THREADS: usize = 4;
    const PER_THREAD: u64 = 10_000;

    let counter = Arc::new(Mutex::new(0u64));
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let c = Arc::clone(&counter);
        handles.push(thread::spawn(move || {
            for _ in 0..PER_THREAD {
                let mut g = c.lock().unwrap();
                *g += 1;
            }
            t
        }));
    }
    let mut joined = Vec::new();
    for h in handles {
        joined.push(h.join().expect("thread panicked"));
    }
    joined.sort_unstable();

    let total = *counter.lock().unwrap();
    let expected = THREADS as u64 * PER_THREAD;
    println!("threads joined = {joined:?}");
    println!("counter total = {total} (expected {expected})");
    assert_eq!(total, expected, "shared-counter race or lost update");
    check_thread_services();
    println!("std::thread + Mutex OK");
}
