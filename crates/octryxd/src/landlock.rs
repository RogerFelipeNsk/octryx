//! Landlock support for the Linux sandbox launcher.

#[cfg(target_os = "linux")]
pub fn landlock_abi() -> Option<u32> {
    // Ask the safe Landlock wrapper to require an ABI-2-only right. This probe
    // intentionally reports the minimum ABI required by Octryx, not a kernel's
    // possibly newer ABI number.
    use landlock::{AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr};
    Ruleset::default()
        .handle_access(AccessFs::Refer)
        .ok()?
        .set_compatibility(CompatLevel::HardRequirement)
        .create()
        .ok()?;
    Some(2)
}

#[cfg(not(target_os = "linux"))]
pub fn landlock_abi() -> Option<u32> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn landlock_abi_is_supported_by_test_kernel() {
        assert!(super::landlock_abi().is_some_and(|abi| abi >= 2));
    }
}
