//! A UniFFI library that knows nothing about recorders, and uses names that
//! `recorders-core` uses too.

uniffi::setup_scaffolding!();

/// Collides with `recorders_core::Status` in one Swift module.
#[derive(uniffi::Record)]
pub struct Status {
    pub text: String,
}

/// Returns a greeting.
#[uniffi::export]
pub fn status() -> Status {
    Status {
        text: "unrelated crate says hello".into(),
    }
}
