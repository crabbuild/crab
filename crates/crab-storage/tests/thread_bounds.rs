#![recursion_limit = "32"]

// A downstream user must not traverse the HTTP connection pool merely to
// move a Store between tasks; that graph made server trait checking explode.
#[test]
fn store_thread_safety_has_bounded_trait_depth() {
    fn thread_safe<T: Send + Sync>() {}

    thread_safe::<crab_storage::Store>();
}
