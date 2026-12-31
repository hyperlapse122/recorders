/// Whether a recorder operation is supported and what it requires.
///
/// Support describes the connected model and protocol. The preconditions are
/// checked when the operation is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum MaintenanceSupport {
    /// This driver does not expose the operation for the connected device.
    Unsupported,
    /// There must be no active or paused recording.
    RequiresIdle,
    /// The recorder must be registered, idle, and have no stored recordings.
    RequiresRegisteredIdleAndEmpty,
}

/// The maintenance operations available through a vendor recorder API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MaintenanceCapabilities {
    /// Remove the recorder's owner.
    pub unbind_ownership: MaintenanceSupport,
    /// Format the recorder's storage.
    pub format_storage: MaintenanceSupport,
    /// Restore the recorder to its factory state.
    pub factory_reset: MaintenanceSupport,
    /// Remove the Apple Find My pairing.
    pub reset_find_my: MaintenanceSupport,
    /// Give another user access through their own account.
    pub grant_access: MaintenanceSupport,
    /// Remove access previously given to another user's account.
    pub revoke_access: MaintenanceSupport,
}
