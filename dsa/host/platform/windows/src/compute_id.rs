//! The name HCS knows the Android VM by, and making the VM when something is left of the one
//! before.
//!
//! HCS names each VM by its compute system ID and gives it a VM ID made from that name, so each
//! user's VM has the same VM ID at every start. Two things can be left of an earlier VM:
//!
//! - a compute system by that name, which this service made: it is ended first, and the new VM
//!   takes the name;
//! - a partition with that VM ID that HCS no longer knows, when Hyper-V's VM worker process
//!   ended without the partition being removed. HCS then lists no VM by that name, so there is
//!   nothing to end through it, and Hyper-V refuses a new VM with the same VM ID
//!   ([`PARTITION_STILL_THERE`]). The new VM then takes a fresh name, and so a fresh VM ID,
//!   instead of every start being refused until the partition goes.
//!
//! The VM's network keeps the user's own name (`crate::hcn`); only HCS sees the fresh one.

use std::fmt;

/// `HRESULT_FROM_WIN32(ERROR_BAD_COMMAND)`: what Hyper-V answers a VM whose VM ID names a
/// partition that still exists ("the partition could not be made", Hyper-V-Worker events 3040
/// and 3110).
pub const PARTITION_STILL_THERE: i32 = 0x8007_0016_u32 as i32;

/// What HCS does for [`create_clearing_leftovers`]; HCS itself on Windows, a fake in the tests.
pub trait ComputeSystems {
    type System;
    type Error: fmt::Display;
    /// The HRESULT of `error`, when it has one.
    fn hresult(error: &Self::Error) -> Option<i32>;
    /// The compute system named `id`, when HCS has one.
    fn open(&mut self, id: &str) -> Result<Option<Self::System>, Self::Error>;
    /// Ends `system` at once and lets it go.
    fn terminate(&mut self, system: Self::System) -> Result<(), Self::Error>;
    /// Makes (but does not start) the compute system `id` from `document`.
    fn create(&mut self, id: &str, document: &str) -> Result<Self::System, Self::Error>;
}

/// The name the next VM is made under: the user's own, until Hyper-V would not take it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeId {
    base: String,
    current: String,
    fresh: u32,
}

impl ComputeId {
    pub fn new(base: &str) -> ComputeId {
        ComputeId {
            base: base.to_string(),
            current: base.to_string(),
            fresh: 0,
        }
    }

    /// The name the next VM is made under, and the one the running VM has.
    pub fn current(&self) -> &str {
        &self.current
    }

    /// The user's own name, which the VM goes by everywhere but HCS.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Moves to a name HCS has not had from this service: the user's name and a number.
    fn renew(&mut self) -> &str {
        self.fresh += 1;
        self.current = format!("{}-r{}", self.base, self.fresh + 1);
        &self.current
    }
}

/// Makes the VM named `id` from `document`, clearing what is left of the one before: a compute
/// system by that name is ended first, and when Hyper-V still has a partition with that VM ID
/// the VM is made under a fresh name ([`ComputeId`] keeps it for the starts after). Each step
/// goes to `log`. The error is the last attempt's.
pub fn create_clearing_leftovers<C: ComputeSystems>(
    hcs: &mut C,
    id: &mut ComputeId,
    document: &str,
    log: &mut dyn FnMut(&str),
) -> Result<C::System, C::Error> {
    match hcs.open(id.current()) {
        Ok(Some(left)) => {
            log(&format!(
                "{}: a VM by this name was left from before; ending it first",
                id.current()
            ));
            if let Err(why) = hcs.terminate(left) {
                log(&format!(
                    "{}: the VM left from before could not be ended ({why})",
                    id.current()
                ));
            }
        }
        Ok(None) => {}
        Err(why) => log(&format!(
            "{}: could not ask HCS whether a VM by this name is left from before ({why})",
            id.current()
        )),
    }
    match hcs.create(id.current(), document) {
        Err(why) if C::hresult(&why) == Some(PARTITION_STILL_THERE) => {
            let old = id.current().to_string();
            let fresh = id.renew().to_string();
            log(&format!(
                "{old}: Hyper-V still has a partition with this VM's ID although HCS has no VM by \
                 this name (its worker process ended without the partition being removed), so a \
                 VM with that ID cannot be made ({why}); Android starts as {fresh} instead, \
                 under a new VM ID"
            ));
            hcs.create(&fresh, document)
        }
        made => made,
    }
}
