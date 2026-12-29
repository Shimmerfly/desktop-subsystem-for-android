//! The guests the tests start: each says what its test is about, and the rest is that of a guest
//! that has nothing to tell.
//!
//! A real launcher never is one ([`GuestLauncher`] says why), so this is built for the tests
//! alone.

use std::time::{Duration, Instant};

use dsa_protocol::auth::BootSecret;
use dsx_process::orders::Quiet;

use crate::session::{GuestExit, GuestLauncher, GuestStall, PrerequisiteChange};

/// A [`GuestLauncher`] for a test, which only has to start and stop.
pub trait TestGuest: Send + 'static {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String>;

    fn stop(&mut self, timeout: Duration) -> Result<(), String>;

    fn can_power_off(&self) -> bool {
        false
    }

    fn ask_power_off(&mut self, within: Duration) -> Result<(), String> {
        let _ = within;
        Err("this kind of guest cannot be asked to power off".into())
    }

    fn ask_kernel_to_end(&mut self) -> Result<(), String> {
        Err("this kind of guest has no kernel to ask".into())
    }

    fn awake_time(&self) -> Duration {
        crate::awake::now()
    }

    fn exited(&mut self) -> Option<String> {
        None
    }

    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        let _ = exit;
        false
    }

    fn diagnostics(&mut self) -> Option<String> {
        None
    }

    fn failure_side(&mut self) -> crate::start_failure::FailureSide {
        crate::start_failure::FailureSide::Guest
    }

    fn host_virtualization(&mut self) -> crate::host_virtualization::HostVirtualization {
        crate::host_virtualization::HostVirtualization::unknown()
    }

    fn crash_console(&mut self) -> Option<String> {
        None
    }

    fn vm_id(&self) -> Option<String> {
        None
    }

    fn prints_through_links(&self) -> bool {
        false
    }

    fn graphics_window(&self) -> Option<crate::graphics_memory::DataWindow> {
        None
    }

    fn prerequisite(&mut self) -> Option<String> {
        None
    }

    fn prerequisite_again(&self) -> Option<Instant> {
        None
    }

    fn notify_prerequisite(&mut self, change: PrerequisiteChange) {
        let _ = change;
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        let _ = stall;
        None
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        false
    }

    fn freeze(&mut self) -> Result<(), String> {
        Err("this kind of guest cannot be frozen".into())
    }

    fn thaw(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn watch_disk_volume(&mut self, changed: crate::host_volume::VolumeChanged) {
        let _ = changed;
    }

    fn let_go_of_unused(&mut self, quiet: Quiet) {
        let _ = quiet;
    }

    fn starts_again(&mut self, _was_up: bool) -> bool {
        false
    }

    fn app_opens(&mut self, _package: &str) {}
}

impl<T: TestGuest> GuestLauncher for T {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        TestGuest::start(self, secret)
    }

    fn stop(&mut self, timeout: Duration) -> Result<(), String> {
        TestGuest::stop(self, timeout)
    }

    fn can_power_off(&self) -> bool {
        TestGuest::can_power_off(self)
    }

    fn ask_power_off(&mut self, within: Duration) -> Result<(), String> {
        TestGuest::ask_power_off(self, within)
    }

    fn ask_kernel_to_end(&mut self) -> Result<(), String> {
        TestGuest::ask_kernel_to_end(self)
    }

    fn awake_time(&self) -> Duration {
        TestGuest::awake_time(self)
    }

    fn exited(&mut self) -> Option<String> {
        TestGuest::exited(self)
    }

    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        TestGuest::notify_exit(self, exit)
    }

    fn starts_again(&mut self, was_up: bool) -> bool {
        TestGuest::starts_again(self, was_up)
    }

    fn diagnostics(&mut self) -> Option<String> {
        TestGuest::diagnostics(self)
    }

    fn failure_side(&mut self) -> crate::start_failure::FailureSide {
        TestGuest::failure_side(self)
    }

    fn host_virtualization(&mut self) -> crate::host_virtualization::HostVirtualization {
        TestGuest::host_virtualization(self)
    }

    fn crash_console(&mut self) -> Option<String> {
        TestGuest::crash_console(self)
    }

    fn vm_id(&self) -> Option<String> {
        TestGuest::vm_id(self)
    }

    fn prints_through_links(&self) -> bool {
        TestGuest::prints_through_links(self)
    }

    fn graphics_window(&self) -> Option<crate::graphics_memory::DataWindow> {
        TestGuest::graphics_window(self)
    }

    fn prerequisite(&mut self) -> Option<String> {
        TestGuest::prerequisite(self)
    }

    fn prerequisite_again(&self) -> Option<Instant> {
        TestGuest::prerequisite_again(self)
    }

    fn notify_prerequisite(&mut self, change: PrerequisiteChange) {
        TestGuest::notify_prerequisite(self, change)
    }

    fn explain_stall(&mut self, stall: GuestStall) -> Option<String> {
        TestGuest::explain_stall(self, stall)
    }

    fn agent_refused_for_keys(&mut self) -> bool {
        TestGuest::agent_refused_for_keys(self)
    }

    fn freeze(&mut self) -> Result<(), String> {
        TestGuest::freeze(self)
    }

    fn thaw(&mut self) -> Result<(), String> {
        TestGuest::thaw(self)
    }

    fn watch_disk_volume(&mut self, changed: crate::host_volume::VolumeChanged) {
        TestGuest::watch_disk_volume(self, changed)
    }

    fn let_go_of_unused(&mut self, quiet: Quiet) {
        TestGuest::let_go_of_unused(self, quiet)
    }

    fn app_opens(&mut self, package: &str) {
        TestGuest::app_opens(self, package)
    }
}
